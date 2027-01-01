// SPDX-License-Identifier: MIT
// Copyright (c) 2026 Cua AI, Inc.

//! Cross-platform window-snapshot coverage signals.
//!
//! A browser permission bubble is browser chrome, not page content. Chromium
//! may composite that chrome in the requested window or in a popup/child
//! surface which is visible only in a desktop capture. A single-window backend
//! therefore cannot always prove that no browser-owned blocker exists. Keep
//! that platform-specific limitation explicit and machine-readable.
//!
//! A browser can also leave its web-document root with nothing inside it: a
//! stalled cross-origin redirect in Safari shows the target URL in the
//! address bar while the page stays blank and `AXWebArea` has no children
//! until the page is reloaded (arunsanna/cua#11). [`page_is_empty`] judges
//! what a walk saw in each web-document root, and `get_window_state` turns
//! that into [`EMPTY_WEB_AREA_NOTE`]. The Windows (UIA) and Linux (AT-SPI)
//! walkers record no such observations yet, so they never report it.

use serde_json::{json, Value};

pub const BROWSER_CHROME_COVERAGE_STATUS: &str = "not_observable_in_window_scope";
pub const BROWSER_CHROME_MAY_BE_INCOMPLETE_STATUS: &str = "may_be_incomplete_in_window_scope";

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum BrowserChromeCaptureCoverage {
    NotObservable,
    MayBeIncomplete,
}

impl BrowserChromeCaptureCoverage {
    fn status(self) -> &'static str {
        match self {
            Self::NotObservable => BROWSER_CHROME_COVERAGE_STATUS,
            Self::MayBeIncomplete => BROWSER_CHROME_MAY_BE_INCOMPLETE_STATUS,
        }
    }
}

/// Describe the browser-chrome coverage limit of a Chromium-family window
/// snapshot.
///
/// This deliberately does **not** claim that a prompt is present. Presence is
/// not reliably complete from a single native-window surface on every
/// supported platform. It also carries no prompt text or choices, so routine
/// traces can retain the recovery signal without retaining permission content.
pub fn mark_browser_chrome_capture_coverage(
    structured: &mut Value,
    coverage: Option<BrowserChromeCaptureCoverage>,
) {
    let Some(coverage) = coverage else { return };

    structured["capture_coverage"] = json!({
        "browser_chrome": {
            "status": coverage.status()
        },
        "recovery": {
            "when": "verified_window_action_ineffective",
            "inspect": "get_desktop_state",
            "act_target": {
                "kind": "desktop",
                "display_id": "primary"
            },
            "verify": "get_desktop_state"
        }
    });
}

/// Structured field that carries [`EMPTY_WEB_AREA_NOTE`].
pub const EMPTY_WEB_AREA_FIELD: &str = "empty_web_area";

/// The hint for a browser window whose web content area holds nothing. It
/// names no URL, title or page text.
pub const EMPTY_WEB_AREA_NOTE: &str =
    "This window's web content area is empty: the accessibility tree holds the \
     browser chrome (toolbar, address bar) but no page elements, as when a page \
     load or redirect has stalled or the tab is blank. Wait briefly and read \
     again, or reload the page (Cmd+R on macOS, Ctrl+R elsewhere) before acting \
     on page content.";

/// What a tree walk saw inside one web-document root (`AXWebArea`,
/// `RootWebArea`, `DocumentWeb`, `document`) that it reached. Nested
/// documents (iframes) are part of their root's subtree, not observations of
/// their own.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub struct WebAreaObservation {
    /// Rows the walk kept beneath the root (not counting the root itself).
    pub rendered_descendants: usize,
    /// Whether the root's children were inside the `max_depth` budget. When
    /// false, an empty subtree only means the walk did not look.
    pub children_within_depth: bool,
    /// Whether the walk left out any node beneath the root.
    pub incomplete_inside: bool,
}

impl WebAreaObservation {
    /// True only when the walk fully covered the root and found nothing.
    fn provably_empty(self) -> bool {
        self.rendered_descendants == 0 && self.children_within_depth && !self.incomplete_inside
    }
}

/// Whether the window's page holds nothing.
///
/// True only when the walk reached at least one web-document root and every
/// one it reached was fully walked and empty. False when something else
/// explains an empty area: a `query` projection, a walk cut short by its node
/// or time budget, or a root at or past `max_depth`. A window with no
/// web-document root (a non-browser app) has no page to be empty.
pub fn page_is_empty(
    web_areas: &[WebAreaObservation],
    query_active: bool,
    walk_truncated: bool,
) -> bool {
    !query_active
        && !walk_truncated
        && !web_areas.is_empty()
        && web_areas.iter().all(|area| area.provably_empty())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn walked(rendered_descendants: usize) -> WebAreaObservation {
        WebAreaObservation {
            rendered_descendants,
            children_within_depth: true,
            incomplete_inside: false,
        }
    }

    #[test]
    fn a_fully_walked_empty_web_area_is_an_empty_page() {
        assert!(page_is_empty(&[walked(0)], false, false));
        assert!(EMPTY_WEB_AREA_NOTE.contains("Cmd+R") && EMPTY_WEB_AREA_NOTE.contains("Ctrl+R"));
        // Privacy-minimal: no URL or page-content placeholders.
        for leak in ["http", "://", "{"] {
            assert!(!EMPTY_WEB_AREA_NOTE.contains(leak), "note leaks {leak}");
        }
    }

    #[test]
    fn a_populated_web_area_is_not_an_empty_page() {
        assert!(!page_is_empty(&[walked(1)], false, false));
        assert!(!page_is_empty(&[walked(166)], false, false));
        // One populated root among several means the page did render.
        assert!(!page_is_empty(&[walked(0), walked(3)], false, false));
    }

    #[test]
    fn a_query_depth_or_budget_limited_walk_proves_no_empty_page() {
        assert!(!page_is_empty(&[walked(0)], true, false));
        assert!(!page_is_empty(&[walked(0)], false, true));
        let beyond_depth = WebAreaObservation {
            children_within_depth: false,
            ..walked(0)
        };
        let cut_inside = WebAreaObservation {
            incomplete_inside: true,
            ..walked(0)
        };
        for unseen in [beyond_depth, cut_inside] {
            assert!(!page_is_empty(&[unseen], false, false));
            // One empty root does not outweigh another the walk could not see into.
            assert!(!page_is_empty(&[walked(0), unseen], false, false));
        }
    }

    #[test]
    fn a_window_without_web_content_has_no_empty_page() {
        assert!(!page_is_empty(&[], false, false));
    }

    #[test]
    fn browser_window_declares_capture_coverage_without_claiming_presence() {
        let mut before = json!({
            "window_id": 7,
            "pid": 42,
            "tree_markdown": "page=unchanged",
            "screenshot_width": 900,
            "screenshot_height": 640
        });
        let mut after_visible_browser_blocker = before.clone();

        mark_browser_chrome_capture_coverage(
            &mut before,
            Some(BrowserChromeCaptureCoverage::NotObservable),
        );
        mark_browser_chrome_capture_coverage(
            &mut after_visible_browser_blocker,
            Some(BrowserChromeCaptureCoverage::NotObservable),
        );

        // Even when the page-owned state is byte-for-byte unchanged, callers
        // receive an explicit recovery branch instead of treating the window
        // snapshot as proof that the action was ignored.
        assert_eq!(before, after_visible_browser_blocker);
        assert_eq!(
            before["capture_coverage"]["browser_chrome"]["status"],
            BROWSER_CHROME_COVERAGE_STATUS
        );
        assert_eq!(
            before["capture_coverage"]["recovery"]["when"],
            "verified_window_action_ineffective"
        );
        assert!(before["capture_coverage"]["recovery"]
            .get("escalate")
            .is_none());
        assert_eq!(
            before["capture_coverage"]["recovery"]["inspect"],
            "get_desktop_state"
        );
        assert_eq!(
            before["capture_coverage"]["recovery"]["act_target"],
            json!({"kind": "desktop", "display_id": "primary"})
        );
        assert!(before.get("browser_chrome_prompt").is_none());
    }

    #[test]
    fn signal_is_privacy_minimal_and_does_not_change_non_browser_snapshots() {
        let mut ordinary = json!({"window_id": 9, "pid": 3});
        let unchanged = ordinary.clone();
        mark_browser_chrome_capture_coverage(&mut ordinary, None);
        assert_eq!(ordinary, unchanged);

        let mut browser = unchanged;
        mark_browser_chrome_capture_coverage(
            &mut browser,
            Some(BrowserChromeCaptureCoverage::MayBeIncomplete),
        );
        assert_eq!(
            browser["capture_coverage"]["browser_chrome"]["status"],
            BROWSER_CHROME_MAY_BE_INCOMPLETE_STATUS
        );
        let public = browser.to_string();
        for sensitive_key in ["text", "message", "choice", "allow", "deny"] {
            assert!(
                !public.contains(sensitive_key),
                "coverage signal leaked a prompt-content field: {public}"
            );
        }
    }
}
