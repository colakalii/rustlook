//! `parser-engine`'in [`PartSink`]'ini şifreli blob deposuna bağlar.
//!
//! Her parça için bir `tokio::io::duplex` borusu açılır: ayrıştırıcı bir uca
//! yazar, ayrı bir görev diğer ucu [`MailSyncStore::store_blob`]'a akıtır.
//! Böylece ek ne kadar büyük olursa olsun bellekte en fazla boru tamponu kadar
//! veri bulunur.

use rustlook_core::model::BlobRef;
use rustlook_core::ports::MailSyncStore;
use rustlook_core::{DomainError, DomainResult};
use parser_engine::mime::{PartSink, SinkPart};
use std::io;
use std::pin::Pin;
use std::sync::Arc;
use std::task::{Context, Poll};
use tokio::io::{AsyncWrite, AsyncWriteExt, DuplexStream};
use tokio::task::JoinHandle;

/// Boru tamponu.
const PIPE_BUFFER: usize = 64 * 1024;

/// Blob deposuna akıtan sink.
#[derive(Clone)]
pub struct BlobSink {
    store: Arc<dyn MailSyncStore>,
}

impl std::fmt::Debug for BlobSink {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("BlobSink").finish_non_exhaustive()
    }
}

impl BlobSink {
    /// Yeni sink.
    #[must_use]
    pub fn new(store: Arc<dyn MailSyncStore>) -> Self {
        Self { store }
    }
}

/// Parça yazıcısı: borunun yazma ucu + depoya akıtan görev.
#[derive(Debug)]
pub struct BlobWriter {
    pipe: DuplexStream,
    task: Option<JoinHandle<DomainResult<BlobRef>>>,
}

impl Drop for BlobWriter {
    fn drop(&mut self) {
        // finish çağrılmadan bırakıldı (ayrıştırma hatası): yarım blob yazılmasın.
        if let Some(task) = self.task.take() {
            task.abort();
        }
    }
}

impl AsyncWrite for BlobWriter {
    fn poll_write(mut self: Pin<&mut Self>, cx: &mut Context<'_>, buf: &[u8]) -> Poll<io::Result<usize>> {
        Pin::new(&mut self.pipe).poll_write(cx, buf)
    }

    fn poll_flush(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<io::Result<()>> {
        Pin::new(&mut self.pipe).poll_flush(cx)
    }

    fn poll_shutdown(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<io::Result<()>> {
        Pin::new(&mut self.pipe).poll_shutdown(cx)
    }
}

/// Bir okuma akışını depoya yazan görevi başlatır ve yazma ucunu döndürür.
pub(crate) fn spawn_blob_writer(store: Arc<dyn MailSyncStore>) -> BlobWriter {
    let (pipe, reader) = tokio::io::duplex(PIPE_BUFFER);
    let task = tokio::spawn(async move { store.store_blob(Box::pin(reader)).await });
    BlobWriter { pipe, task: Some(task) }
}

/// Yazma ucunu kapatır ve depolama sonucunu bekler.
pub(crate) async fn finish_blob_writer(mut writer: BlobWriter) -> DomainResult<BlobRef> {
    let shutdown = writer.pipe.shutdown().await;
    let task = writer
        .task
        .take()
        .ok_or_else(|| DomainError::Integrity("blob yazıcısı iki kez kapatıldı".into()))?;
    let stored = task.await.map_err(|e| DomainError::TaskFailed {
        context: "blob yazma",
        message: e.to_string(),
    })?;
    // Depolama hatası, boru kapatma hatasından daha anlamlıdır.
    let blob = stored?;
    shutdown.map_err(|e| DomainError::io("blob borusu", &e))?;
    Ok(blob)
}

#[async_trait::async_trait]
impl PartSink for BlobSink {
    type Writer = BlobWriter;
    type Stored = BlobRef;

    async fn create(&mut self, _part: &SinkPart) -> DomainResult<BlobWriter> {
        Ok(spawn_blob_writer(Arc::clone(&self.store)))
    }

    async fn finish(&mut self, writer: BlobWriter) -> DomainResult<BlobRef> {
        finish_blob_writer(writer).await
    }
}
