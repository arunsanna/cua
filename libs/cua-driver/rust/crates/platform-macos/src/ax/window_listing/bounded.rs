// SPDX-License-Identifier: MIT
// Copyright (c) 2026 Cua AI, Inc.

//! The reads of [`super::AxWindowListing::read`] that ask an app several questions
//! in a row. Each asks `within` right before every read: it caps that read at
//! the time left and says whether any is. Once none is, the answer is `None`,
//! unknown, never the part that was read.

use crate::ax::bindings::{kAXErrorCannotComplete, AXError};
use crate::ax::exact_target::MAX_SHEET_NESTING;

/// `None` when the app did not answer the read in time. Any other error is an
/// answer: there is no such value.
fn answered<T>(read: Result<Option<T>, AXError>) -> Option<Option<T>> {
    match read {
        Ok(value) => Some(value),
        Err(error) if error == kAXErrorCannotComplete => None,
        Err(_) => Some(None),
    }
}

/// Whether an element's role is one a snapshot matches, and its CGWindowID.
pub(super) fn facts(
    within: impl Fn() -> bool,
    role: impl FnOnce() -> Option<String>,
    window_id: impl FnOnce() -> Result<Option<u32>, AXError>,
) -> Option<(bool, Option<u32>)> {
    let role = within().then(role)??;
    let is_window = matches!(role.as_str(), "AXWindow" | "AXSheet");
    Some((is_window, answered(within().then(window_id)?)?))
}

/// The app's children, focused window and main window.
pub(super) fn exposed<E>(
    within: impl Fn() -> bool,
    children: impl FnOnce() -> Option<Vec<E>>,
    reference: impl Fn(&str) -> Result<Option<E>, AXError>,
) -> Option<Vec<E>> {
    if !within() {
        return None;
    }
    let mut exposed = children()?;
    for attribute in ["AXFocusedWindow", "AXMainWindow"] {
        if !within() {
            return None;
        }
        exposed.extend(answered(reference(attribute))?);
    }
    // With no time left, none of these could be asked what it is.
    within().then_some(exposed)
}

/// The CGWindowIDs of the sheets attached to `window`: its `AXSheet` children,
/// and theirs. The snapshot's `attached_sheets` finds the same ones without a
/// deadline. A child whose role, or a sheet whose id, was not answered may be
/// the window looked for, so it makes the answer unknown too.
pub(super) fn sheet_ids<E>(
    window: &E,
    within: impl Fn(&E) -> bool,
    children: impl Fn(&E) -> Option<Vec<E>>,
    is_sheet: impl Fn(&E) -> Option<bool>,
    window_id: impl Fn(&E) -> Option<u32>,
) -> Option<Vec<u32>> {
    let sheets_of = |parent: &E, ids: &mut Vec<u32>| {
        if !within(parent) {
            return None;
        }
        let mut sheets = Vec::new();
        for child in children(parent)? {
            if !within(&child) {
                return None;
            }
            if !is_sheet(&child)? {
                continue;
            }
            if !within(&child) {
                return None;
            }
            ids.push(window_id(&child)?);
            sheets.push(child);
        }
        Some(sheets)
    };
    let mut ids = Vec::new();
    let mut level = sheets_of(window, &mut ids)?;
    for _ in 1..MAX_SHEET_NESTING {
        let mut next = Vec::new();
        for sheet in &level {
            next.extend(sheets_of(sheet, &mut ids)?);
        }
        level = next;
    }
    Some(ids)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ax::bindings::{kAXErrorIllegalArgument, kAXErrorNoValue};
    use crate::ax::window_listing::{collect, tests::window as window_info};
    use std::cell::{Cell, RefCell};
    use std::collections::HashSet;

    /// A fake AX element: CGWindowID, whether it is a sheet, its children.
    #[derive(Clone)]
    struct Element(u32, bool, Vec<Element>);

    /// Window 1 holds a button, sheet 3 with nested sheet 4, and sheet 5.
    fn window() -> Element {
        let nested = Element(4, true, Vec::new());
        Element(
            1,
            false,
            vec![
                Element(2, false, Vec::new()),
                Element(3, true, vec![nested]),
                Element(5, true, Vec::new()),
            ],
        )
    }

    /// Walks `window()` on a clock that allows `budget` reads. Returns the
    /// answer and every read made, in order.
    fn walk(budget: usize) -> (Option<Vec<u32>>, Vec<String>) {
        let reads = RefCell::new(Vec::new());
        let read = |what: &str, element: &Element| {
            reads.borrow_mut().push(format!("{what} {}", element.0));
        };
        let ids = sheet_ids(
            &window(),
            |_| reads.borrow().len() < budget,
            |element| {
                read("children", element);
                Some(element.2.clone())
            },
            |element| {
                read("role", element);
                Some(element.1)
            },
            |element| {
                read("id", element);
                Some(element.0)
            },
        );
        (ids, reads.into_inner())
    }

    #[test]
    fn every_nested_sheet_is_found_within_the_deadline() {
        let (ids, reads) = walk(usize::MAX);
        assert_eq!(ids, Some(vec![3, 5, 4]));
        assert_eq!(
            reads,
            [
                "children 1",
                "role 2",
                "role 3",
                "id 3",
                "role 5",
                "id 5",
                "children 3",
                "role 4",
                "id 4",
                "children 5",
                "children 4",
            ]
        );
    }

    /// Wherever the deadline falls, between children, between a child's two
    /// reads or between levels, no read follows it and the sheets found so far
    /// are not passed off as all of them.
    #[test]
    fn a_deadline_partway_through_the_sheets_is_unknown() {
        let (_, all) = walk(usize::MAX);
        for budget in 0..all.len() {
            let (ids, reads) = walk(budget);
            assert_eq!(ids, None, "after {budget} reads");
            assert_eq!(reads, all[..budget], "after {budget} reads");
        }
        assert_eq!(walk(all.len()).0, Some(vec![3, 5, 4]));
    }

    #[test]
    fn an_unanswered_sheet_read_is_unknown() {
        let children = |element: &Element| Some(element.2.clone());
        let role = |element: &Element| Some(element.1);
        let id = |element: &Element| Some(element.0);
        let within = |_: &Element| true;
        assert_eq!(sheet_ids(&window(), within, |_| None, role, id), None);
        assert_eq!(sheet_ids(&window(), within, children, |_| None, id), None);
        assert_eq!(sheet_ids(&window(), within, children, role, |_| None), None);
    }

    /// The reads made of the app itself stop at the deadline too.
    #[test]
    fn a_deadline_partway_through_the_app_reads_is_unknown() {
        let all = ["AXChildren", "AXFocusedWindow", "AXMainWindow"];
        // The clock allows `budget` reads; the last one uses up what is left.
        for budget in 0..=all.len() {
            let reads = RefCell::new(Vec::new());
            let answer = exposed(
                || reads.borrow().len() < budget,
                || {
                    reads.borrow_mut().push("AXChildren".to_owned());
                    Some(vec![1])
                },
                |attribute| {
                    reads.borrow_mut().push(attribute.to_owned());
                    Ok(Some(2))
                },
            );
            assert_eq!(answer, None, "after {budget} reads");
            assert_eq!(reads.into_inner(), all[..budget], "after {budget} reads");
        }
        let main_only = |attribute: &str| Ok((attribute == "AXMainWindow").then_some(2));
        assert_eq!(
            exposed(|| true, || Some(vec![1]), main_only),
            Some(vec![1, 2])
        );
        let asked = Cell::new(false);
        let unanswered = exposed(
            || true,
            || None::<Vec<u32>>,
            |_| {
                asked.set(true);
                Ok(None)
            },
        );
        assert_eq!(unanswered, None);
        assert!(
            !asked.get(),
            "an app that did not answer is not asked again"
        );
    }

    #[test]
    fn a_reference_read_that_timed_out_is_unknown() {
        for failing in ["AXFocusedWindow", "AXMainWindow"] {
            let read = |error: AXError| {
                exposed(
                    || true,
                    || Some(vec![1]),
                    |attribute| {
                        if attribute == failing {
                            Err(error)
                        } else {
                            Ok(Some(2))
                        }
                    },
                )
            };
            assert_eq!(read(kAXErrorCannotComplete), None, "{failing}");
            // An app without such a window answered.
            assert_eq!(read(kAXErrorNoValue), Some(vec![1, 2]), "{failing}");
        }
    }

    /// Windows 1 and 2 are in `AXWindows`; the id read of window 2 fails.
    #[test]
    fn a_window_id_read_that_timed_out_is_unknown() {
        let listing = |error: AXError| {
            collect(
                &[1, 2],
                || Some(vec![Ok(Some(1)), Err(error)]),
                || Some(Vec::new()),
                |id| facts(|| true, || Some("AXWindow".to_owned()), || *id),
                |_| Some(Vec::new()),
            )
        };
        let timed_out = listing(kAXErrorCannotComplete);
        assert_eq!(timed_out.listed, None);
        assert_eq!(timed_out.resolves(&window_info(1, 1)), Some(true));
        assert_eq!(timed_out.resolves(&window_info(2, 1)), None);

        // Any other error is an answer: that element has no CGWindowID.
        let no_id = listing(kAXErrorIllegalArgument);
        assert_eq!(no_id.listed, Some(HashSet::from([1])));
        assert_eq!(no_id.resolves(&window_info(2, 1)), Some(false));
    }
}
