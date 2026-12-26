// SPDX-License-Identifier: MIT
// Copyright (c) 2026 Cua AI, Inc.

//! Which of an app's windows `get_window_state` can read, without walking any
//! of their trees.
//!
//! WindowServer lists windows no `AXWindow` stands for: hidden tab windows,
//! ordered-out panels, notification surfaces. A snapshot of one is refused as
//! `ax_window_unresolved` (arunsanna/cua#33). This module applies the match
//! the snapshot makes, an `AXWindow` or attached sheet with the exact
//! CGWindowID, to all of a process's windows at once: one `AXWindows` read per
//! process, and the app's other window references only when that list leaves a
//! wanted window out.

mod bounded;

use std::collections::{HashMap, HashSet};
use std::time::{Duration, Instant};

use core_foundation::base::{CFRelease, CFTypeRef};

use super::bindings::{
    ax_get_window_id, ax_get_window_id_checked, cap_messaging_timeout, copy_ax_windows_or_error,
    copy_children_checked, copy_element_attr_checked, copy_string_attr,
    kAXErrorAttributeUnsupported, kAXErrorNoValue, AXError, AXIsProcessTrusted,
    AXUIElementCreateApplication, AXUIElementRef,
};
use super::snapshot::RetainedElement;
use crate::windows::WindowInfo;

/// AX messaging timeout of each read, in seconds, or the time left if shorter.
const AX_TIMEOUT_S: f32 = 0.25;

/// No new read starts once a process has taken this long.
const READ_BUDGET: Duration = Duration::from_millis(300);

/// Smallest edge, in points, of a window worth naming in place of another.
const MIN_SIBLING_EDGE_PT: f64 = 2.0;

/// What one process's accessibility interface says about its windows.
#[derive(Debug, Default)]
pub(crate) struct AxWindowListing {
    /// CGWindowIDs in `AXWindows`. `None` when that list could not be read.
    pub(crate) listed: Option<HashSet<u32>>,
    /// CGWindowIDs a snapshot resolves.
    readable: HashSet<u32>,
    /// Every read was answered, so a window missing here has no `AXWindow`.
    complete: bool,
}

impl AxWindowListing {
    /// Whether `get_window_state` can resolve `window`. `None` when that is
    /// not known without trying: the app did not answer, or the window is on
    /// another Space, where `AXWindows` omits readable windows too.
    pub(crate) fn resolves(&self, window: &WindowInfo) -> Option<bool> {
        if self.readable.contains(&window.window_id) {
            Some(true)
        } else if !self.complete || window.on_current_space == Some(false) {
            None
        } else {
            Some(false)
        }
    }

    /// The listing of `pid`, read until each of `wanted` is found or every
    /// source has been asked. Unknown without Accessibility access.
    pub(crate) fn read(pid: i32, wanted: &[u32]) -> Self {
        // SAFETY: `app` is checked for null and released below. Each source
        // returns +1 elements, which `own` hands to a RetainedElement.
        unsafe {
            if !AXIsProcessTrusted() {
                return Self::default();
            }
            let app = AXUIElementCreateApplication(pid);
            if app.is_null() {
                return Self::default();
            }
            let deadline = Instant::now() + READ_BUDGET;
            // Asked right before each read below. A copied element starts with
            // the process default timeout, so each one needs its own cap.
            let within = |element: AXUIElementRef| {
                cap_messaging_timeout(element, deadline, Some(AX_TIMEOUT_S))
            };
            let raw = |element: &RetainedElement| element.as_ptr() as AXUIElementRef;
            let listing = collect(
                wanted,
                || within(app).then(|| own_all(copy_ax_windows_or_error(app)))?,
                || {
                    bounded::exposed(
                        || within(app),
                        || own_all(copy_children_checked(app)),
                        |attribute| {
                            let window = copy_element_attr_checked(app, attribute)?;
                            Ok(window.map(|window| own(window)))
                        },
                    )
                },
                |element| {
                    let element = raw(element);
                    bounded::facts(
                        || within(element),
                        || copy_string_attr(element, "AXRole"),
                        || ax_get_window_id_checked(element),
                    )
                },
                |window| {
                    bounded::sheet_ids(
                        window,
                        |element| within(raw(element)),
                        |element| own_all(copy_children_checked(raw(element))),
                        |element| Some(copy_string_attr(raw(element), "AXRole")? == "AXSheet"),
                        |element| ax_get_window_id(raw(element)),
                    )
                },
            );
            CFRelease(app as CFTypeRef);
            listing
        }
    }
}

/// Hands a +1 element to a [`RetainedElement`], which releases it on drop.
///
/// # Safety
///
/// `element` must be a live element the caller owns one reference to.
unsafe fn own(element: AXUIElementRef) -> RetainedElement {
    let owned = RetainedElement::retain(element as usize);
    CFRelease(element as CFTypeRef);
    owned
}

/// The elements of one list read. An app that has no such list answered "no
/// windows"; any other error leaves the answer unknown.
///
/// # Safety
///
/// As for [`own`], for every element.
unsafe fn own_all(read: Result<Vec<AXUIElementRef>, AXError>) -> Option<Vec<RetainedElement>> {
    match read {
        Ok(elements) => Some(elements.into_iter().map(|element| own(element)).collect()),
        Err(error) if error == kAXErrorNoValue || error == kAXErrorAttributeUnsupported => {
            Some(Vec::new())
        }
        Err(_) => None,
    }
}

/// The decision of [`AxWindowListing::read`] over its sources. `exposed` holds
/// the app's children, focused window and main window. `facts` tells whether an
/// element's role is one a snapshot matches, `AXWindow` or `AXSheet`, and its
/// CGWindowID. A source that returns
/// `None` was not answered. `exposed` and `sheets` are read only while one of
/// `wanted` is still missing.
fn collect<E>(
    wanted: &[u32],
    ax_windows: impl FnOnce() -> Option<Vec<E>>,
    exposed: impl FnOnce() -> Option<Vec<E>>,
    facts: impl Fn(&E) -> Option<(bool, Option<u32>)>,
    sheets: impl Fn(&E) -> Option<Vec<u32>>,
) -> AxWindowListing {
    // An app that does not answer the first read would only time out again.
    let Some(listed) = ax_windows() else {
        return AxWindowListing::default();
    };
    let mut listing = AxWindowListing {
        listed: Some(HashSet::new()),
        complete: true,
        ..AxWindowListing::default()
    };
    let missing =
        |listing: &AxWindowListing| wanted.iter().any(|id| !listing.readable.contains(id));
    // Records one element and tells whether it is a window.
    let admit = |listing: &mut AxWindowListing, element: &E, from_ax_windows: bool| {
        let Some((is_window, id)) = facts(element) else {
            listing.complete = false;
            if from_ax_windows {
                listing.listed = None;
            }
            return false;
        };
        if let (true, Some(id), Some(listed)) = (from_ax_windows, id, &mut listing.listed) {
            listed.insert(id);
        }
        if is_window {
            listing.readable.extend(id);
        }
        is_window
    };
    let mut windows = Vec::new();
    for element in listed {
        if admit(&mut listing, &element, true) {
            windows.push(element);
        }
    }
    if missing(&listing) {
        match exposed() {
            Some(exposed) => {
                for element in exposed {
                    if admit(&mut listing, &element, false) {
                        windows.push(element);
                    }
                }
            }
            None => listing.complete = false,
        }
    }
    // A sheet is not a top-level element: it hangs off the window it covers.
    for window in &windows {
        if !missing(&listing) {
            break;
        }
        match sheets(window) {
            Some(ids) => listing.readable.extend(ids),
            None => listing.complete = false,
        }
    }
    listing
}

/// The listing of every process that owns one of `windows`. `read` is asked
/// once per process, all at the same time, so one app that does not answer
/// costs a single timeout however many others are listed.
pub(crate) fn listings_by_pid(
    windows: &[WindowInfo],
    read: impl Fn(i32, &[u32]) -> AxWindowListing + Sync,
) -> HashMap<i32, AxWindowListing> {
    let mut ids_by_pid: HashMap<i32, Vec<u32>> = HashMap::new();
    for window in windows {
        ids_by_pid
            .entry(window.pid)
            .or_default()
            .push(window.window_id);
    }
    let read = &read;
    std::thread::scope(|scope| {
        let reads: Vec<_> = ids_by_pid
            .iter()
            .map(|(&pid, ids)| (pid, scope.spawn(move || read(pid, ids))))
            .collect();
        reads
            .into_iter()
            .map(|(pid, read)| (pid, read.join().unwrap_or_default()))
            .collect()
    })
}

/// Another window of `pid` that `get_window_state` can read, for a caller
/// whose `window_id` it cannot. Given up on once the reads have run out.
pub(crate) async fn readable_sibling_bounded(pid: i32, window_id: u32) -> Option<u32> {
    let read = tokio::task::spawn_blocking(move || {
        let windows = crate::windows::pid_windows_with_space_snapshot(pid, false).windows;
        let ids: Vec<u32> = windows.iter().map(|window| window.window_id).collect();
        readable_sibling(&windows, &AxWindowListing::read(pid, &ids), window_id)
    });
    tokio::time::timeout(READ_BUDGET * 3, read)
        .await
        .ok()?
        .ok()
        .flatten()
}

/// The readable window a user would most likely mean instead of `window_id`:
/// on screen before off screen, an ordinary window before a floating one, a
/// titled one before an untitled one, then the one nearest the front.
fn readable_sibling(
    windows: &[WindowInfo],
    listing: &AxWindowListing,
    window_id: u32,
) -> Option<u32> {
    windows
        .iter()
        .filter(|window| {
            window.window_id != window_id
                && window.bounds.width >= MIN_SIBLING_EDGE_PT
                && window.bounds.height >= MIN_SIBLING_EDGE_PT
                && listing.resolves(window) == Some(true)
        })
        .max_by_key(|window| {
            (
                window.is_on_screen,
                window.layer == 0,
                !window.title.trim().is_empty(),
                window.z_index,
            )
        })
        .map(|window| window.window_id)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::Mutex;

    /// A fake AX element: (is a window or sheet, CGWindowID, attached sheets).
    type Element = (bool, Option<u32>, Vec<u32>);

    fn ax_window(id: u32) -> Element {
        (true, Some(id), Vec::new())
    }

    fn listing(
        wanted: &[u32],
        ax_windows: Option<Vec<Element>>,
        exposed: Option<Vec<Element>>,
    ) -> AxWindowListing {
        collect(
            wanted,
            || ax_windows,
            || exposed,
            |element| Some((element.0, element.1)),
            |element| Some(element.2.clone()),
        )
    }

    pub(super) fn window(window_id: u32, pid: i32) -> WindowInfo {
        WindowInfo {
            window_id,
            pid,
            app_name: "Terminal".into(),
            title: "shell".into(),
            bounds: crate::windows::WindowBounds {
                x: 0.0,
                y: 0.0,
                width: 800.0,
                height: 600.0,
            },
            layer: 0,
            z_index: Some(1),
            is_on_screen: true,
            current_space_id: Some(4),
            on_current_space: Some(true),
            space_ids: Some(vec![4]),
        }
    }

    /// Terminal on Jarvis: the front tab's window is in `AXWindows`, the
    /// hidden tab's window is in no source at all.
    #[test]
    fn a_window_no_source_lists_does_not_resolve() {
        let menu_bar = (false, None, Vec::new());
        let listing = listing(
            &[14025, 13959],
            Some(vec![ax_window(14025)]),
            Some(vec![menu_bar, ax_window(14025)]),
        );
        assert_eq!(listing.resolves(&window(14025, 1)), Some(true));
        let hidden_tab = WindowInfo {
            is_on_screen: false,
            on_current_space: None,
            space_ids: None,
            ..window(13959, 1)
        };
        assert_eq!(listing.resolves(&hidden_tab), Some(false));
        // Safari's ordered-out panel keeps its Space and is refused as well.
        let ordered_out = WindowInfo {
            is_on_screen: false,
            ..window(4954, 1)
        };
        assert_eq!(listing.resolves(&ordered_out), Some(false));
    }

    #[test]
    fn a_fully_listed_app_is_asked_for_its_ax_windows_only() {
        let listing = collect(
            &[1, 2],
            || Some(vec![ax_window(1), ax_window(2)]),
            || panic!("every wanted window is already found"),
            |element| Some((element.0, element.1)),
            |_| panic!("every wanted window is already found"),
        );
        assert_eq!(listing.resolves(&window(1, 1)), Some(true));
        assert_eq!(listing.resolves(&window(2, 1)), Some(true));
    }

    /// The snapshot also resolves a window only `AXChildren` or the focused
    /// window names, and a sheet through the window it hangs off.
    #[test]
    fn exposed_windows_and_attached_sheets_resolve() {
        let listing = listing(
            &[1, 2, 3],
            Some(vec![(true, Some(1), vec![3])]),
            Some(vec![ax_window(2)]),
        );
        for id in [1, 2, 3] {
            assert_eq!(listing.resolves(&window(id, 1)), Some(true), "window {id}");
        }
        assert_eq!(listing.listed, Some(HashSet::from([1])));
    }

    /// `AXWindows` may hold an element of another role. The snapshot does not
    /// match it, so it must not be called readable.
    #[test]
    fn a_listed_element_that_is_not_an_ax_window_does_not_resolve() {
        let listing = listing(
            &[7],
            Some(vec![(false, Some(7), Vec::new())]),
            Some(Vec::new()),
        );
        assert_eq!(listing.resolves(&window(7, 1)), Some(false));
        assert_eq!(listing.listed, Some(HashSet::from([7])));
    }

    #[test]
    fn an_unanswered_read_or_another_space_is_unknown() {
        let silent = listing(&[1], None, None);
        assert_eq!(silent.resolves(&window(1, 1)), None);
        assert_eq!(silent.listed, None);

        let half = listing(&[1, 2], Some(vec![ax_window(1)]), None);
        assert_eq!(half.resolves(&window(1, 1)), Some(true));
        assert_eq!(half.resolves(&window(2, 1)), None);

        let stopped = collect(
            &[1],
            || Some(vec![ax_window(1)]),
            || Some(Vec::new()),
            |_| None,
            |_| None,
        );
        assert_eq!(stopped.resolves(&window(1, 1)), None);
        assert_eq!(stopped.listed, None);

        let sheets_unread = collect(
            &[1, 2],
            || Some(vec![ax_window(1)]),
            || Some(Vec::new()),
            |element| Some((element.0, element.1)),
            |_| None,
        );
        assert_eq!(sheets_unread.resolves(&window(2, 1)), None);

        let answered = listing(&[1], Some(Vec::new()), Some(Vec::new()));
        let off_space = WindowInfo {
            is_on_screen: false,
            on_current_space: Some(false),
            ..window(1, 1)
        };
        assert_eq!(answered.resolves(&off_space), None);
        assert_eq!(answered.resolves(&window(1, 1)), Some(false));
    }

    #[test]
    fn each_process_is_read_once_for_all_of_its_windows() {
        let asked = Mutex::new(Vec::new());
        let windows = [window(1, 10), window(2, 20), window(3, 10)];
        let listings = listings_by_pid(&windows, |pid, ids| {
            asked.lock().unwrap().push((pid, ids.to_vec()));
            listing(ids, Some(vec![ax_window(1)]), Some(Vec::new()))
        });
        let mut asked = asked.into_inner().unwrap();
        asked.sort();
        assert_eq!(asked, [(10, vec![1, 3]), (20, vec![2])]);
        let resolved: Vec<_> = windows
            .iter()
            .map(|window| listings[&window.pid].resolves(window))
            .collect();
        assert_eq!(resolved, [Some(true), Some(false), Some(false)]);
    }

    #[test]
    fn the_sibling_is_the_readable_window_nearest_the_user() {
        let hidden = WindowInfo {
            is_on_screen: false,
            z_index: None,
            ..window(1, 1)
        };
        let palette = WindowInfo {
            layer: 3,
            z_index: Some(9),
            ..window(2, 1)
        };
        let back = window(3, 1);
        let front = WindowInfo {
            z_index: Some(5),
            ..window(4, 1)
        };
        let unreadable = WindowInfo {
            z_index: Some(8),
            ..window(5, 1)
        };
        let windows = [hidden, palette, back, front, unreadable];
        let all = listing(
            &[1, 2, 3, 4, 5],
            Some([1, 2, 3, 4].map(ax_window).to_vec()),
            Some(Vec::new()),
        );
        assert_eq!(readable_sibling(&windows, &all, 5), Some(4));
        assert_eq!(
            readable_sibling(&windows, &all, 4),
            Some(3),
            "the refused window never names itself"
        );
        let only_hidden = listing(&[1, 5], Some(vec![ax_window(1)]), Some(Vec::new()));
        assert_eq!(readable_sibling(&windows, &only_hidden, 5), Some(1));
        let none = listing(&[1, 5], Some(Vec::new()), Some(Vec::new()));
        assert_eq!(readable_sibling(&windows, &none, 5), None);
    }
}
