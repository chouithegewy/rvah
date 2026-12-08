use parking_lot::Mutex;
use std::{path::PathBuf, sync::Arc};

use anyhow::Context;
use bitvec::{boxed::BitBox, order::Msb0, slice::BitSlice, vec::BitVec};
use tracing::debug_span;

use crate::{spawn_utils::BlockingSpawner, storage::filesystem::OurFileExt};

pub trait BitV: Send + Sync {
    fn as_slice(&self) -> &BitSlice<u8, Msb0>;
    fn as_slice_mut(&mut self) -> &mut BitSlice<u8, Msb0>;
    fn into_dyn(self) -> Box<dyn BitV>;
    fn as_bytes(&self) -> &[u8];
    /// With `false`, return only after this snapshot is durably stored.
    fn flush(&mut self, flush_async: bool) -> anyhow::Result<()>;
}

pub type BoxBitV = Box<dyn BitV>;

struct DiskFlushRequest {
    snapshot: BitBox<u8, Msb0>,
    version: u64,
}

struct DiskWriter {
    file: std::fs::File,
    durable_version: u64,
}

pub struct DiskBackedBitV {
    bv: BitBox<u8, Msb0>,
    flush_tx: tokio::sync::mpsc::UnboundedSender<DiskFlushRequest>,
    writer: Arc<Mutex<DiskWriter>>,
    version: u64,
}

impl Drop for DiskBackedBitV {
    fn drop(&mut self) {
        if self
            .flush_tx
            .send(DiskFlushRequest {
                snapshot: self.bv.clone(),
                version: self.version + 1,
            })
            .is_err()
        {
            tracing::warn!("error flushing bitv on drop: flusher task is dead")
        }
    }
}

// NOTE on mmap. rqbit used it for a while, but it has issues on slow disks.
// We want writes to bitv to be instant in RAM. However when disk is slow, occasionally
// the writes stall which blocks the executor.
// Thus this separate "thread" of flushing was implemented.
impl DiskBackedBitV {
    pub async fn new(filename: PathBuf, spawner: BlockingSpawner) -> anyhow::Result<Self> {
        let buf = tokio::fs::read(&filename)
            .await
            .with_context(|| format!("error reading {filename:?}"))?;
        let bv = BitVec::from_vec(buf).into_boxed_bitslice();

        // blocking file to avoid double-buffering and double-memcpy
        let file = spawner
            .block_in_place_with_semaphore(|| {
                std::fs::OpenOptions::new()
                    .write(true)
                    .create(false)
                    .open(&filename)
            })
            .await
            .with_context(|| format!("error opening {filename:?}"))?;

        let writer = Arc::new(Mutex::new(DiskWriter {
            file,
            durable_version: 0,
        }));
        let background = writer.clone();
        let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel::<DiskFlushRequest>();
        librqbit_core::spawn_utils::spawn(
            debug_span!("diskbitv-flusher"),
            "DiskBackedBitV::flusher".to_owned(),
            async move {
                while let Some(mut req) = rx.recv().await {
                    while let Ok(r) = rx.try_recv() {
                        req = r;
                    }
                    if let Err(e) = spawner
                        .block_in_place_with_semaphore(|| {
                            Self::write_snapshot(&mut background.lock(), &req)
                        })
                        .await
                    {
                        tracing::error!("error flushing bitfield: {e:#}");
                    }
                }
                Ok::<_, anyhow::Error>(())
            },
        );
        Ok(Self {
            bv,
            flush_tx: tx,
            writer,
            version: 0,
        })
    }

    fn write_snapshot(writer: &mut DiskWriter, req: &DiskFlushRequest) -> anyhow::Result<()> {
        // A synchronous invalidation may overtake queued snapshots. They must
        // never restore old have bits after its data has been released.
        if req.version <= writer.durable_version {
            return Ok(());
        }
        writer.file.pwrite_all(0, req.snapshot.as_raw_slice())?;
        writer.file.sync_all()?;
        writer.durable_version = req.version;
        Ok(())
    }
}

#[async_trait::async_trait]
impl BitV for BitBox<u8, Msb0> {
    fn as_slice(&self) -> &BitSlice<u8, Msb0> {
        self.as_bitslice()
    }

    fn as_slice_mut(&mut self) -> &mut BitSlice<u8, Msb0> {
        self.as_mut_bitslice()
    }

    fn as_bytes(&self) -> &[u8] {
        self.as_raw_slice()
    }

    fn flush(&mut self, _flush_async: bool) -> anyhow::Result<()> {
        Ok(())
    }

    fn into_dyn(self) -> Box<dyn BitV> {
        Box::new(self)
    }
}

impl BitV for DiskBackedBitV {
    fn as_slice(&self) -> &BitSlice<u8, Msb0> {
        self.bv.as_bitslice()
    }

    fn as_slice_mut(&mut self) -> &mut BitSlice<u8, Msb0> {
        self.bv.as_mut_bitslice()
    }

    fn as_bytes(&self) -> &[u8] {
        self.bv.as_raw_slice()
    }

    fn flush(&mut self, flush_async: bool) -> anyhow::Result<()> {
        self.version = self
            .version
            .checked_add(1)
            .context("bitfield version exhausted")?;
        let req = DiskFlushRequest {
            snapshot: self.bv.clone(),
            version: self.version,
        };
        if flush_async {
            self.flush_tx.send(req).context("flusher task is dead")
        } else {
            // Deliberately synchronous: the caller must not punch data holes until
            // invalidation is acknowledged. No dependency on this runtime polling.
            Self::write_snapshot(&mut self.writer.lock(), &req)
        }
    }

    fn into_dyn(self) -> Box<dyn BitV> {
        Box::new(self)
    }
}

impl BitV for Box<dyn BitV> {
    fn as_slice(&self) -> &BitSlice<u8, Msb0> {
        (**self).as_slice()
    }

    fn as_slice_mut(&mut self) -> &mut BitSlice<u8, Msb0> {
        (**self).as_slice_mut()
    }

    fn as_bytes(&self) -> &[u8] {
        (**self).as_bytes()
    }

    fn flush(&mut self, flush_async: bool) -> anyhow::Result<()> {
        (**self).flush(flush_async)
    }

    fn into_dyn(self) -> Box<dyn BitV> {
        self
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[tokio::test]
    async fn durable_invalidation_overtakes_queued_have_and_survives_restart() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("bits");
        std::fs::write(&path, [255]).unwrap();
        let mut bits = DiskBackedBitV::new(path.clone(), BlockingSpawner::new(1))
            .await
            .unwrap();
        bits.flush(true).unwrap();
        bits.as_slice_mut().fill(false);
        bits.flush(false).unwrap();
        // This current-thread runtime has not polled the async flusher yet.
        assert_eq!(std::fs::read(&path).unwrap(), [0]);
        tokio::time::sleep(std::time::Duration::from_millis(25)).await;
        assert_eq!(std::fs::read(&path).unwrap(), [0]);
        let restored = DiskBackedBitV::new(path, BlockingSpawner::new(1))
            .await
            .unwrap();
        assert!(!restored.as_slice().any());
    }
    #[test]
    fn durable_flush_reports_a_storage_failure() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("bits");
        std::fs::write(&path, [255]).unwrap();
        let (tx, _rx) = tokio::sync::mpsc::unbounded_channel();
        let mut bits = DiskBackedBitV {
            bv: BitVec::<u8, Msb0>::from_vec(vec![0]).into_boxed_bitslice(),
            flush_tx: tx,
            writer: Arc::new(Mutex::new(DiskWriter {
                file: std::fs::File::open(&path).unwrap(),
                durable_version: 0,
            })),
            version: 0,
        };
        assert!(bits.flush(false).is_err());
        assert_eq!(std::fs::read(path).unwrap(), [255]);
    }
}
