//! The document engine as the VM asks it: questions about a document (its
//! pages' text, outline, labels, search) answered synchronously by the
//! embedder (crates/romacs-vm-gui/src/documents.rs), which owns the engine.
//! The engine is the process's, shared by every VM in it, so the host is
//! too: set once at startup. Showing a document is the display's
//! (`DisplayHost::create_document`).
use romacs_display_protocol::document::{DocumentAnswer, DocumentQuery};
use std::sync::OnceLock;

/// Why [`DocumentHost::query`] did not answer.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum DocumentHostError {
    /// The caller's quit predicate fired while waiting.
    Cancelled,
    /// The engine reported an error (missing file, wrong password, damaged PDF, timeout).
    Failed(String),
}

/// The embedder's document engine.
pub trait DocumentHost: Send + Sync {
    /// QUERY about the document in PATH, opened with PASSWORD if it needs one,
    /// polling CANCELLED during blocking waits.
    ///
    /// # Errors
    /// [`DocumentHostError::Cancelled`] when CANCELLED fired, or
    /// [`DocumentHostError::Failed`] for engine/document errors.
    fn query(
        &self,
        path: &str,
        password: Option<&str>,
        query: DocumentQuery,
        cancelled: &dyn Fn() -> bool,
    ) -> Result<DocumentAnswer, DocumentHostError>;
}

static HOST: OnceLock<Box<dyn DocumentHost>> = OnceLock::new();

/// Make HOST the process's document engine; a second call is ignored.
pub fn set_document_host(host: Box<dyn DocumentHost>) {
    let _ = HOST.set(host);
}

/// QUERY of the process's document engine about PATH, polling CANCELLED.
///
/// # Errors
/// The engine's, cancellation, or that no engine is set (a VM embedded without one).
pub(crate) fn query(
    path: &str,
    password: Option<&str>,
    query: DocumentQuery,
    cancelled: &dyn Fn() -> bool,
) -> Result<DocumentAnswer, DocumentHostError> {
    HOST.get()
        .ok_or_else(|| {
            DocumentHostError::Failed("Romacs was built without a document engine".to_owned())
        })?
        .query(path, password, query, cancelled)
}
