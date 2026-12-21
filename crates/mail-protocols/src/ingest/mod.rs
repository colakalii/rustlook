//! Sunucudan gelen iletilerin yerel modele dönüştürülmesi.

pub mod blob_sink;
pub mod message;

pub use blob_sink::{BlobSink, BlobWriter};
pub use message::{RemoteMeta, ingest_full, ingest_headers, parse_stored};
