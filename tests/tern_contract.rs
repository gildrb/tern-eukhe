use eukhe_tern::mobile::{compact, editor_props, thumbnail, Phase};
use eukhe_tern::model::{App, Tool, ToolPhase};
use tern_sdk::{wire::Cell, Capabilities};

#[test]
fn external_prompts_never_take_a_partial_draft_or_its_attachments() {
    let startup = editor_props(Phase::Starting, false, "already typed", true);
    assert!(startup.typeahead);
    assert!(!startup.sendable && !startup.can_submit);

    let empty = editor_props(Phase::Running, false, "", false);
    assert!(!empty.typeahead);
    assert!(empty.sendable && !empty.can_submit);
    for (text, attached, can_submit) in
        [("", true, true), ("ok", false, true), (" \n", false, false)]
    {
        let draft = editor_props(Phase::Running, false, text, attached);
        assert!(!draft.sendable);
        assert_eq!(draft.can_submit, can_submit);
    }

    let pending = editor_props(Phase::Running, true, "draft", true);
    assert!(!pending.sendable && !pending.can_submit);
}

#[test]
fn editor_density_depends_on_available_space_not_keyboard_features() {
    let mut caps = Capabilities {
        features: vec!["hold".into(), "picker-tap".into(), "tray".into()],
        cols: 80,
        cell: Some(Cell { w: 9.0, h: 18.0 }),
        ..Capabilities::default()
    };
    assert!(!compact(&caps));
    caps.cols = 40;
    assert!(compact(&caps));
    caps.features.clear();
    assert!(compact(&caps));
    caps.cell = Some(Cell { w: 16.0, h: 32.0 });
    assert!(!compact(&caps));
}

#[test]
fn previews_preserve_aspect_and_do_not_upscale_small_images() {
    assert_eq!(thumbnail(1536, 864), (96.0, 54.0));
    assert_eq!(thumbnail(600, 800), (48.0, 64.0));
    assert_eq!(thumbnail(24, 16), (24.0, 16.0));
    assert_eq!(thumbnail(1, u32::MAX), (1.0, 64.0));
}

#[test]
fn tool_disclosure_survives_status_changes_without_affecting_other_calls() {
    let mut app = App::new(String::new());
    let mut first = Tool::new("one", "bash", serde_json::Value::Null);
    first.phase = ToolPhase::Running;
    first.started_at_ms = Some(1_000);
    assert!(!app.tool_collapsed(&first));
    app.set_tool_collapsed(&first.id, true);
    assert!(app.tool_collapsed(&first));
    app.set_tool_collapsed(&first.id, false);
    first.phase = ToolPhase::Done;
    first.ended_at_ms = Some(1_500);
    let mut second = first.clone();
    second.id = "two".into();
    assert!(app.tool_collapsed(&second));
    assert!(!app.tool_collapsed(&first));
}
