//! JSON scanning over borrowed bytes, shared by consumers with different
//! value representations. Neither the scan nor the compact copy needs an
//! evaluator, so the host can retain JSON without building Lisp values.
//!
//! serde_json gives neither the byte offsets of each token nor a place to
//! stop and go on, and its errors are not GNU's cursor: the scanner does
//! all three.

#![forbid(unsafe_code)]

pub mod scanner;

pub mod compact;

pub mod strings;
