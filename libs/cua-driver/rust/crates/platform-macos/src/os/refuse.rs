// SPDX-License-Identifier: MIT
// Copyright (c) 2026 Cua AI, Inc.

//! What a refusal of one window's input says beside its cause.

use crate::{
    apps, ax::snapshot::RetainedElement, input::ax_actions::ensure_ax_action_enabled,
    input::skylight,
};
use cua_driver_core::{
    action_record::EscalationKind,
    desktop_state::spawn_blocking,
    os::{Refusal, RefusalCode},
};

/// A call whose own arguments can't be used.
pub(crate) fn bad_argument(detail: impl Into<std::borrow::Cow<'static, str>>) -> Refusal {
    Refusal::new(RefusalCode::InvalidArguments, detail)
}

pub(crate) fn needs_window() -> Refusal {
    bad_argument("this input is addressed to one exact window").reason("window_id_required")
}

/// A script another app did not run, or may have run.
pub(crate) fn script_refused(code: &'static str, detail: String) -> Refusal {
    match code {
        "automation_consent_required" => Refusal::new(RefusalCode::PermissionDenied, detail),
        "automation_timeout" | "save_unconfirmed" | "rename_unconfirmed" => {
            Refusal::uncertain(detail)
        }
        _ => Refusal::failed(detail),
    }
    .reason(code)
}

/// The refusal `error` stands for, with its target. Some controls are disabled only while their app
/// is behind, so only then the foreground is recommended.
pub(crate) fn input_failed(
    (pid, window): (i32, Option<u32>),
    foreground: bool,
    error: impl Into<Refusal>,
) -> Refusal {
    let refusal: Refusal = error.into();
    if refusal.is(RefusalCode::ElementDisabled) {
        let refusal = refusal.target(pid as u32, window.map(u64::from));
        return if !foreground && apps::frontmost_pid() != Some(pid) {
            refusal.escalate(EscalationKind::RetryWithForegroundDelivery)
        } else {
            refusal
        };
    }
    refusal
}

/// Refuse a disabled element before any input: the snapshot can be stale. Activation can enable the
/// control of an app that is behind, so a foreground call reads it after that.
pub(crate) async fn refuse_if_disabled(
    (pid, window): (i32, u32),
    element: &RetainedElement,
    action: &'static str,
    foreground: bool,
) -> Result<(), Refusal> {
    if foreground && apps::frontmost_pid() != Some(pid) {
        return Ok(());
    }
    let element = element.clone();
    let read = move || ensure_ax_action_enabled(element.as_ptr(), action);
    let Ok(Err(error)) = tokio::task::spawn_blocking(read).await else {
        return Ok(());
    };
    let refusal = input_failed((pid, Some(window)), foreground, error);
    // Any other failed read proves nothing about the control.
    if refusal.is(RefusalCode::ElementDisabled) {
        Err(refusal)
    } else {
        Ok(())
    }
}

/// The `input` of [`refuse_unproven_panel`] for keys and their focus click.
pub(crate) const KEYBOARD_INPUT: &str = "keyboard input";

/// Refuse `input` ("drag", [`KEYBOARD_INPUT`]) for a modal panel that
/// accessibility does not show to be reachable, in either delivery mode
/// (arunsanna/cua#32). type_text, press_key, scroll's keys and drag ask before
/// they activate, click or post anything: a focus click would press the panel's
/// button, pid-routed keys go to whatever window is key, and a refused drag
/// must not leave the app in front.
pub(crate) async fn refuse_unproven_panel(
    input: &str,
    pid: i32,
    window: Option<u32>,
) -> Result<(), Refusal> {
    let Some(wid) = window.filter(|&wid| !crate::windows::known_not_modal_panel(wid)) else {
        return Ok(());
    };
    if panel_is_unproven(pid, wid, crate::ax::bindings::ax_window_ids_of_pid).await? {
        return Err(unproven_panel(input, pid, wid));
    }
    Ok(())
}

fn unproven_panel(input: &str, pid: i32, window: u32) -> Refusal {
    Refusal::new(
        RefusalCode::ForegroundUnavailable,
        format!(
            "window {window} is an alert or dialog that accessibility does not list, or its app \
             did not answer accessibility, so nothing proves that the {input} would reach it; \
             dismiss it with click on its button instead (this window_id, the button's x,y and \
             delivery_mode:\"foreground\")"
        ),
    )
    .target(pid as u32, u64::from(window))
}

type AxWindowIds = fn(i32) -> Option<std::collections::HashSet<u32>>;

/// [`crate::windows::is_unproven_modal_panel`] off the async threads. A check
/// that fails has read nothing, so it is asked again as if `AXWindows` were
/// unreadable.
async fn panel_is_unproven(
    pid: i32,
    wid: u32,
    ax_window_ids: AxWindowIds,
) -> Result<bool, Refusal> {
    let check = |ax_window_ids: AxWindowIds| {
        spawn_blocking(move || {
            crate::windows::is_unproven_modal_panel(pid, wid, || ax_window_ids(pid))
        })
    };
    match check(ax_window_ids).await {
        Ok(unproven) => Ok(unproven),
        Err(_) => check(|_| None).await.map_err(Refusal::task),
    }
}

/// A background step whose focus record got `SLPSPostEventRecordTo` status
/// 1002 (invalid connection). Nothing was sent to the target.
pub(crate) fn windowserver_connection_refusal(pid: i32, window: Option<u32>) -> Refusal {
    Refusal::background(format!(
        "WindowServer answered {} (invalid connection) to this process, which must be restarted",
        skylight::WINDOWSERVER_INVALID_CONNECTION
    ))
    .reason("windowserver_connection_invalid")
    .target(pid as u32, window.map(u64::from))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{
        os::{testing::published, State},
        windows::TEST_MODAL_PANEL,
    };
    use std::sync::Arc;

    #[test]
    fn input_for_an_unproven_panel_points_at_the_click_that_dismisses_it() {
        for input in [KEYBOARD_INPUT, "drag"] {
            let refusal = published(unproven_panel(input, 42, 13978));
            assert_eq!(refusal["code"], "foreground_unavailable");
            assert_eq!(refusal["effect"], "refused");
            let text = refusal["refusal"]["message"].as_str().unwrap();
            assert!(text.contains(&format!("that the {input} would")), "{text}");
            assert!(text.contains("window 13978"), "{text}");
            assert!(text.contains("dismiss it with click"), "{text}");
            assert!(text.contains("delivery_mode:\"foreground\""), "{text}");
        }
    }

    /// arunsanna/cua#32: keys, with and without x,y, and drags are refused. Were
    /// the refusal missing, each call would still stop before any input:
    /// press_key on the dead pid, type_text on its synthesis budget or the
    /// unread screenshot, drag on the unread screenshot.
    #[tokio::test]
    async fn input_to_an_unproven_panel_is_refused_before_delivery() {
        use cua_driver_core::wire::Operation;
        use serde_json::json;
        let state = Arc::new(State::new(false, true, None));
        let (pid, wid) = TEST_MODAL_PANEL;
        let typed = json!({ "text": "a".repeat(1000), "delay_ms": 200 });
        let pressed = json!({ "key": "return" });
        let dragged = json!({ "from_x": 1, "from_y": 2, "to_x": 3, "to_y": 4 });
        let at = |args: &serde_json::Value| {
            let mut args = args.clone();
            (args["x"], args["y"]) = (12.into(), 34.into());
            args
        };
        for delivery_mode in ["foreground", "background"] {
            for (operation, input, mut args) in [
                (Operation::TypeText, KEYBOARD_INPUT, at(&typed)),
                (Operation::TypeText, KEYBOARD_INPUT, typed.clone()),
                (Operation::PressKey, KEYBOARD_INPUT, at(&pressed)),
                (Operation::PressKey, KEYBOARD_INPUT, pressed.clone()),
                (Operation::Drag, "drag", dragged.clone()),
            ] {
                args["pid"] = pid.into();
                args["window_id"] = wid.into();
                args["delivery_mode"] = delivery_mode.into();
                args["session"] = "unproven-panel-input".into();
                let call = args.to_string();
                let expected = published(unproven_panel(input, pid, wid));
                let refused = state.tool(operation).invoke(args).await;
                assert_eq!(refused.is_error, Some(true), "{call}");
                let refused = refused.structured_content.expect("structured");
                assert_eq!(refused["code"], expected["code"], "{call}: {refused}");
                assert_eq!(refused["refusal"], expected["refusal"], "{call}");
            }
        }
        // A window that is not such a panel, or no window, is not refused here.
        for window in [Some(wid - 1), None] {
            assert!(refuse_unproven_panel("drag", pid, window).await.is_ok());
        }
    }

    /// The panel check itself dies: a visible modal panel is still refused, and
    /// any other target is not.
    #[tokio::test]
    async fn a_failed_panel_check_refuses_only_a_modal_panel() {
        let (pid, wid) = TEST_MODAL_PANEL;
        let failed = |_| panic!("check failed");
        assert!(panel_is_unproven(pid, wid, failed).await.unwrap());
        assert!(!panel_is_unproven(pid, wid - 1, failed).await.unwrap());
        // Accessibility lists the panel: its focus is checked at delivery.
        let listed = |_| Some([TEST_MODAL_PANEL.1].into());
        assert!(!panel_is_unproven(pid, wid, listed).await.unwrap());
    }
}
