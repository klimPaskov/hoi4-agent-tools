//! The deterministic tool-text interface the renderer draws labels with.
//!
//! The TypeScript `DeterministicSvgTextRenderer` (`core/svg-text.ts`) shapes text with the
//! bundled Roboto tool font and writes each glyph as a shared `<path>` definition plus a
//! `<use>`. That renderer is shared by the focus, event, technology and GUI renders, so the
//! GUI renderer takes it through this trait and the shared implementation is injected by the
//! caller (see the packet status file for who owns it).

/// Options of one `render` call, as `DeterministicSvgTextOptions`.
#[derive(Clone, Debug, Default)]
pub struct TextOptions {
    pub x: f64,
    pub y: f64,
    pub font_size: f64,
    pub fill: String,
    pub anchor: Option<TextAnchor>,
    pub stroke: Option<String>,
    pub stroke_width: Option<f64>,
    pub weight: Option<f64>,
    pub target_width: Option<f64>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum TextAnchor {
    Start,
    Middle,
    End,
}

impl TextOptions {
    pub fn new(x: f64, y: f64, font_size: f64, fill: &str) -> Self {
        TextOptions { x, y, font_size, fill: fill.to_string(), ..TextOptions::default() }
    }
}

/// One drawing session: it collects the glyph definitions of every `render` call, and
/// `definitions` writes them sorted by id.
pub trait ToolTextRenderer {
    fn measure(&self, text: &str, font_size: f64) -> f64;
    fn render(&mut self, text: &str, options: &TextOptions) -> String;
    fn definitions(&self) -> String;
}

/// Starts a fresh drawing session per SVG.
pub trait ToolTextFactory: Sync {
    fn start(&self) -> Box<dyn ToolTextRenderer>;
}
