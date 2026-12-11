//! Native document views: what the evaluator, the render thread and the
//! renderer exchange about one document surface. The render thread owns the
//! view (scroll, zoom, marks) and draws pages the document engine renders;
//! Lisp sends requests and hears events. Coordinates on a page are PDF points
//! from its top-left corner; pages count from 1.

/// How wide a page is shown.
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum DocumentFit {
    /// The surface's width.
    Width,
    /// The whole page in the surface.
    Page,
    /// Logical pixels per point.
    Scale(f32),
}

/// A rectangle on a page, in points: x0 y0 x1 y1.
pub type PageRect = [f32; 4];

/// A tinted area of a page: a search hit, an agent's mark, a note.
#[derive(Debug, Clone, PartialEq)]
pub struct DocumentMark {
    pub page: u32,
    pub rect: PageRect,
    /// sRGB components and alpha, each 0..=1.
    pub color: [f32; 4],
}

/// What Lisp asks of a live document view.
#[derive(Debug, Clone, PartialEq)]
pub enum DocumentChange {
    /// Scroll by `lines` lines plus `pages` surface heights (negative up),
    /// animated.
    Scroll { lines: f32, pages: f32 },
    /// Show `page` with point `y` of it at the surface's top (the page's top
    /// when None); `center` puts `y` a third of the way down instead.
    Goto { page: u32, y: Option<f32>, center: bool },
    Fit(DocumentFit),
    /// Zoom by a factor around the surface's centre.
    Zoom(f32),
    Invert(bool),
    /// Replace every mark.
    Marks(Vec<DocumentMark>),
    /// New logical size of the surface.
    Resize { width: u32, height: u32 },
    /// Page background shown around pages, sRGB 0..=1.
    Background([f32; 3]),
    /// Drop the text selection.
    Unselect,
}

/// Where the view is: the page at the surface's top third, how far down it
/// the surface's top is (points), and the scale (logical pixels per point).
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct DocumentPlace {
    pub page: u32,
    pub top: f32,
    pub scale: f32,
}

/// What the render thread reports about one document view.
#[derive(Debug, Clone, PartialEq)]
pub enum DocumentEvent {
    /// Open: its page count.
    Ready { pages: u32 },
    /// Could not be opened. Terminal. `password` when it needs one.
    Failed { error: String, password: bool },
    /// The view settled somewhere new (after a scroll, a zoom, a resize).
    Moved(DocumentPlace),
    /// A link was clicked: to a page (and point down it) or a URI.
    Link { page: Option<u32>, y: Option<f32>, uri: Option<String> },
    /// Text was selected with the pointer.
    Selected { page: u32, text: String, rects: Vec<PageRect> },
}

impl DocumentEvent {
    /// The Lisp event type symbol name.
    #[must_use]
    pub fn kind(&self) -> &'static str {
        match self {
            Self::Ready { .. } => "ready",
            Self::Failed { .. } => "failed",
            Self::Moved(_) => "moved",
            Self::Link { .. } => "link",
            Self::Selected { .. } => "selected",
        }
    }
}

/// A question about a document, answered by the document engine without
/// showing it (text for agents, the outline, search).
#[derive(Debug, Clone, PartialEq)]
pub enum DocumentQuery {
    /// Its page count and title.
    Info,
    /// Every page's label, in order.
    Labels,
    /// Its headings, depth-first.
    Outline,
    /// A page's text.
    Text { page: u32 },
    /// A page's links.
    Links { page: u32 },
    /// Where TEXT is on pages FIRST to LAST, whatever its case.
    Search { first: u32, last: u32, text: String },
    /// The text between two points of a page.
    Select { page: u32, from: (f32, f32), to: (f32, f32) },
    /// A PNG of a page, or of RECT of it, WIDTH pixels wide, written to FILE.
    Picture { page: u32, width: u32, file: std::path::PathBuf, rect: Option<PageRect> },
    /// A page's words with their boxes, those centred in RECT when given.
    Words { page: u32, rect: Option<PageRect> },
}

/// A link's destination: a page (and a point down it) or a URI.
#[derive(Debug, Clone, PartialEq)]
pub enum LinkTarget {
    Page { page: u32, y: Option<f32> },
    Uri(String),
}

/// The engine's answer to a [`DocumentQuery`], in the same order.
#[derive(Debug, Clone, PartialEq)]
pub enum DocumentAnswer {
    Info { pages: u32, title: Option<String> },
    Labels(Vec<Option<String>>),
    /// (LEVEL TITLE PAGE) each.
    Outline(Vec<(u32, String, Option<u32>)>),
    Text(String),
    Links(Vec<(PageRect, LinkTarget)>),
    /// Each hit's page and boxes, one per line it covers, in page order.
    Hits(Vec<(u32, Vec<PageRect>)>),
    Selection { text: String, rects: Vec<PageRect> },
    /// The PNG's size and the area of the page it shows, in points.
    Picture { width: u32, height: u32, area: PageRect },
    /// The words, and the same joined into lines, as labels read: (TEXT RECT) each.
    Words { words: Vec<(String, PageRect)>, lines: Vec<(String, PageRect)> },
}
