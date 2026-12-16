// SPDX-License-Identifier: MIT
// Copyright (c) 2026 Cua AI, Inc.

//! Empty web-content detection for the AX walk (arunsanna/cua#11).
//!
//! After a stalled cross-origin redirect, Safari can show the target URL in
//! its address bar while the page stays blank: the window's `AXWebArea` has no
//! children until the page is reloaded. The walk records what it saw beneath
//! each web-document root it reached ([`WebAreaWatch`]), and
//! `get_window_state` turns that into the shared
//! [`cua_driver_core::window_inspection::empty_web_area_note`] hint.
//!
//! An untitled, actionless `AXWebArea` keeps no row of its own in `nodes`, so
//! the observation is taken during the walk rather than read back from rows.

use super::tree::TreeWalkResult;
use cua_driver_core::window_inspection::{self, WebAreaObservation};

/// Whether a node starts a web-document root the walk observes: a web role
/// outside any web content. An iframe's document sits inside its page's web
/// content, so it is part of that root's subtree and not a root of its own.
pub(crate) fn is_outermost_web_root(in_web_content: bool, is_web_role: bool) -> bool {
    is_web_role && !in_web_content
}

/// Measures one web-document root's subtree while the walk covers it.
///
/// `start` clears the walk's sticky `depth_truncated` flag so `finish` can
/// tell whether `max_depth` cut anything beneath this root; `finish` restores
/// the flag for the rest of the walk.
pub(crate) struct WebAreaWatch {
    rows_before: usize,
    outer_depth_truncated: bool,
}

impl WebAreaWatch {
    /// `rows` is the walk's row count after the root's own row, if any.
    pub(crate) fn start(rows: usize, depth_truncated: &mut bool) -> Self {
        let watch = Self {
            rows_before: rows,
            outer_depth_truncated: *depth_truncated,
        };
        *depth_truncated = false;
        watch
    }

    /// `children_walk_depth` is the `max_depth` budget the root's children
    /// were walked at.
    pub(crate) fn finish(
        self,
        rows: usize,
        depth_truncated: &mut bool,
        children_walk_depth: usize,
        max_depth: usize,
    ) -> WebAreaObservation {
        let inside = *depth_truncated;
        *depth_truncated = self.outer_depth_truncated || inside;
        WebAreaObservation {
            rendered_descendants: rows.saturating_sub(self.rows_before),
            children_within_depth: children_walk_depth <= max_depth,
            depth_truncated_inside: inside,
        }
    }
}

/// The empty-web-area hint for a `get_window_state` read, or `None`.
///
/// Only a read that walked the tree, without `query`, and that did not already
/// carry the `web_content_pending` note, can get it.
pub(crate) fn empty_web_area_note(
    tree: Option<&TreeWalkResult>,
    query: Option<&str>,
    web_content_pending_noted: bool,
) -> Option<&'static str> {
    let tree = tree?;
    window_inspection::empty_web_area_note(
        &tree.web_areas,
        query.is_some(),
        tree.truncated,
        web_content_pending_noted,
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ax::tree::{AXNode, DEFAULT_MAX_DEPTH};
    use cua_driver_core::walk_budget::{WalkBudget, WalkOutcome};
    use cua_driver_core::window_inspection::EMPTY_WEB_AREA_NOTE;

    fn row(role: &str, title: Option<&str>, depth: usize, in_web_content: bool) -> AXNode {
        AXNode {
            element_index: None,
            role: role.into(),
            title: title.map(str::to_owned),
            value: None,
            description: None,
            placeholder: None,
            subrole: None,
            identifier: None,
            help: None,
            actions: vec![],
            custom_actions: vec![],
            element_ptr: 0,
            depth,
            parent_element_index: None,
            frame: None,
            value_state: None,
            value_description: None,
            min_value: None,
            max_value: None,
            enabled: None,
            selected: None,
            url: None,
            in_web_content,
        }
    }

    /// A Safari-like window walked the way `walk_element` walks it: the
    /// window, its toolbar and address field, then the `AXWebArea` (at walk
    /// depth `web_area_walk_depth`) with `page_rows` rows beneath it.
    fn safari_walk(
        page_rows: usize,
        web_area_walk_depth: usize,
        max_depth: usize,
    ) -> TreeWalkResult {
        let mut nodes = vec![
            row("AXWindow", Some("Outlook"), 0, false),
            row("AXToolbar", None, 1, false),
            row("AXTextField", Some("Address and Search"), 2, false),
            row("AXWebArea", Some("Untitled"), 1, true),
        ];
        let mut depth_truncated = false;
        let watch = WebAreaWatch::start(nodes.len(), &mut depth_truncated);
        if web_area_walk_depth < max_depth {
            for _ in 0..page_rows {
                nodes.push(row("AXStaticText", Some("Sign in"), 2, true));
            }
        } else if page_rows > 0 {
            // The children sit past max_depth: `walk_element` returns early.
            depth_truncated = true;
        }
        let observation = watch.finish(
            nodes.len(),
            &mut depth_truncated,
            web_area_walk_depth + 1,
            max_depth,
        );
        TreeWalkResult {
            tree_markdown: String::new(),
            nodes,
            truncated: false,
            depth_truncated,
            walk: WalkBudget::nodes_only(250).outcome(),
            window_scope: Some(crate::ax::WindowScope::Matched),
            ax_enumeration: None,
            web_areas: vec![observation],
        }
    }

    #[test]
    fn a_safari_window_with_an_empty_untitled_web_area_gets_the_hint() {
        let tree = safari_walk(0, 1, DEFAULT_MAX_DEPTH);
        assert_eq!(
            empty_web_area_note(Some(&tree), None, false),
            Some(EMPTY_WEB_AREA_NOTE)
        );
    }

    #[test]
    fn a_rendered_page_gets_no_hint() {
        let tree = safari_walk(166, 1, DEFAULT_MAX_DEPTH);
        assert_eq!(tree.web_areas[0].rendered_descendants, 166);
        assert_eq!(empty_web_area_note(Some(&tree), None, false), None);
    }

    #[test]
    fn a_web_area_at_max_depth_gets_no_hint() {
        // Children unknown (none reported) and children present but cut off.
        for page_rows in [0, 5] {
            let tree = safari_walk(page_rows, 3, 3);
            assert!(!tree.web_areas[0].children_within_depth);
            assert_eq!(empty_web_area_note(Some(&tree), None, false), None);
        }
    }

    #[test]
    fn query_pending_and_truncated_reads_get_no_hint() {
        let tree = safari_walk(0, 1, DEFAULT_MAX_DEPTH);
        assert_eq!(empty_web_area_note(Some(&tree), Some("sign"), false), None);
        assert_eq!(empty_web_area_note(Some(&tree), None, true), None);
        let mut cut = safari_walk(0, 1, DEFAULT_MAX_DEPTH);
        cut.walk = WalkOutcome::timed_out(1000, std::time::Duration::from_millis(1000));
        cut.truncated = cut.walk.truncated();
        assert_eq!(empty_web_area_note(Some(&cut), None, false), None);
        assert_eq!(empty_web_area_note(None, None, false), None);
    }

    #[test]
    fn a_window_without_a_web_area_gets_no_hint() {
        let mut tree = safari_walk(0, 1, DEFAULT_MAX_DEPTH);
        tree.nodes.retain(|node| !node.in_web_content);
        tree.web_areas.clear();
        assert_eq!(empty_web_area_note(Some(&tree), None, false), None);
    }

    #[test]
    fn the_watch_scopes_depth_truncation_to_its_root() {
        // A cut before the web area stays set and does not count inside it.
        let mut depth_truncated = true;
        let watch = WebAreaWatch::start(4, &mut depth_truncated);
        assert!(!depth_truncated);
        let seen = watch.finish(4, &mut depth_truncated, 2, DEFAULT_MAX_DEPTH);
        assert!(depth_truncated);
        assert!(!seen.depth_truncated_inside);
        assert_eq!(seen.rendered_descendants, 0);

        // A cut inside the web area is reported and kept for the walk.
        let mut depth_truncated = false;
        let watch = WebAreaWatch::start(4, &mut depth_truncated);
        depth_truncated = true;
        let seen = watch.finish(4, &mut depth_truncated, 2, DEFAULT_MAX_DEPTH);
        assert!(depth_truncated);
        assert!(seen.depth_truncated_inside);
    }

    /// An AX element for [`FakeWalk`]: `row` says whether `walk_element`
    /// would keep a row for it (an untitled, actionless `AXWebArea` keeps
    /// none).
    struct Fake {
        role: &'static str,
        row: bool,
        children: Vec<Fake>,
    }

    fn el(role: &'static str, row: bool, children: Vec<Fake>) -> Fake {
        Fake {
            role,
            row,
            children,
        }
    }

    /// The web-root bookkeeping of `walk_element` (`ax/tree.rs`) over a fake
    /// tree: the depth check, the outermost-root decision, the root's own row,
    /// then a [`WebAreaWatch`] around its children. The AX attribute reads it
    /// skips need a live app.
    struct FakeWalk {
        nodes: Vec<AXNode>,
        depth_truncated: bool,
        web_areas: Vec<WebAreaObservation>,
        max_depth: usize,
    }

    impl FakeWalk {
        fn run(window: &Fake, max_depth: usize) -> TreeWalkResult {
            let mut walk = FakeWalk {
                nodes: Vec::new(),
                depth_truncated: false,
                web_areas: Vec::new(),
                max_depth,
            };
            walk.element(window, 0, false);
            TreeWalkResult {
                tree_markdown: String::new(),
                nodes: walk.nodes,
                truncated: false,
                depth_truncated: walk.depth_truncated,
                walk: WalkBudget::nodes_only(250).outcome(),
                window_scope: Some(crate::ax::WindowScope::Matched),
                ax_enumeration: None,
                web_areas: walk.web_areas,
            }
        }

        fn element(&mut self, node: &Fake, walk_depth: usize, in_web_content: bool) {
            if walk_depth > self.max_depth {
                self.depth_truncated = true;
                return;
            }
            let web_root = is_outermost_web_root(in_web_content, node.role == "AXWebArea");
            let in_web_content = in_web_content || web_root;
            if node.row {
                self.nodes
                    .push(row(node.role, Some("row"), walk_depth, in_web_content));
            }
            let watch =
                web_root.then(|| WebAreaWatch::start(self.nodes.len(), &mut self.depth_truncated));
            for child in &node.children {
                self.element(child, walk_depth + 1, in_web_content);
            }
            if let Some(watch) = watch {
                let seen = watch.finish(
                    self.nodes.len(),
                    &mut self.depth_truncated,
                    walk_depth + 1,
                    self.max_depth,
                );
                self.web_areas.push(seen);
            }
        }
    }

    fn safari(page: Fake) -> Fake {
        el(
            "AXWindow",
            true,
            vec![
                el("AXToolbar", true, vec![el("AXTextField", true, vec![])]),
                page,
            ],
        )
    }

    fn observed(rendered_descendants: usize) -> WebAreaObservation {
        WebAreaObservation {
            rendered_descendants,
            children_within_depth: true,
            depth_truncated_inside: false,
        }
    }

    #[test]
    fn a_nested_iframe_document_is_not_a_second_web_root() {
        // Page -> group -> iframe document -> text: one root, and the
        // iframe's text counts under it.
        let window = safari(el(
            "AXWebArea",
            false,
            vec![el(
                "AXGroup",
                true,
                vec![el(
                    "AXWebArea",
                    false,
                    vec![el("AXStaticText", true, vec![])],
                )],
            )],
        ));
        let tree = FakeWalk::run(&window, DEFAULT_MAX_DEPTH);
        assert_eq!(tree.web_areas, vec![observed(2)]);
        assert_eq!(empty_web_area_note(Some(&tree), None, false), None);
    }

    #[test]
    fn content_only_inside_an_iframe_still_counts_as_rendered() {
        let iframe = el("AXWebArea", false, vec![el("AXStaticText", true, vec![])]);
        let tree = FakeWalk::run(
            &safari(el("AXWebArea", false, vec![iframe])),
            DEFAULT_MAX_DEPTH,
        );
        assert_eq!(tree.web_areas, vec![observed(1)]);
        assert_eq!(empty_web_area_note(Some(&tree), None, false), None);
    }

    #[test]
    fn an_empty_iframe_in_a_rendered_page_is_not_an_empty_observation() {
        let page = el(
            "AXWebArea",
            false,
            vec![
                el("AXStaticText", true, vec![]),
                el("AXWebArea", false, vec![]),
            ],
        );
        let tree = FakeWalk::run(&safari(page), DEFAULT_MAX_DEPTH);
        assert_eq!(tree.web_areas, vec![observed(1)]);
        assert_eq!(empty_web_area_note(Some(&tree), None, false), None);
    }

    #[test]
    fn an_empty_web_area_with_no_row_of_its_own_gets_the_hint() {
        use cua_driver_contract::{ToolOutput, WindowStateOutput};
        use cua_driver_core::window_inspection::EMPTY_WEB_AREA_FIELD;

        let tree = FakeWalk::run(&safari(el("AXWebArea", false, vec![])), DEFAULT_MAX_DEPTH);
        let roles: Vec<&str> = tree.nodes.iter().map(|n| n.role.as_str()).collect();
        assert_eq!(roles, ["AXWindow", "AXToolbar", "AXTextField"]);
        assert_eq!(tree.web_areas, vec![observed(0)]);
        let note = empty_web_area_note(Some(&tree), None, false).unwrap();

        // The field get_window_state adds stays a valid window-state payload.
        let mut structured = serde_json::json!({"pid": 42, "window_id": 7});
        structured[EMPTY_WEB_AREA_FIELD] = serde_json::json!(note);
        let output: WindowStateOutput = serde_json::from_value(structured).unwrap();
        assert_eq!(output.validate(), Ok(()));
        assert_eq!((output.pid, output.window_id), (42, 7));
    }
}
