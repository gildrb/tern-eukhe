use tern_sdk::Capabilities;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Phase {
    Starting,
    Running,
}

pub struct EditorProps {
    pub typeahead: bool,
    pub sendable: bool,
    pub can_submit: bool,
}

pub fn editor_props(phase: Phase, blocked: bool, draft: &str, attached: bool) -> EditorProps {
    let ready = phase == Phase::Running && !blocked;
    EditorProps {
        typeahead: phase == Phase::Starting,
        sendable: ready && !attached && draft.is_empty(),
        can_submit: ready && (attached || !draft.trim().is_empty()),
    }
}

pub fn compact(caps: &Capabilities) -> bool {
    let cell = caps.cell.map_or(8.0, |cell| cell.w);
    caps.cols != 0 && f64::from(caps.cols) * cell < 540.0
}

pub fn thumbnail(width: u32, height: u32) -> (f64, f64) {
    let width = f64::from(width);
    let height = f64::from(height);
    let scale = (width / 96.0).max(height / 64.0).max(1.0);
    ((width / scale).max(1.0), (height / scale).max(1.0))
}
