//! A cache that is a folder: each verified piece becomes a file. It is the
//! first [`CacheSink`], for tests and for measuring what cache duty costs,
//! and it shows what a cache has to do. It opens no connection.
//!
//! Layout: `<dir>/<info hash in hex>/info` holds the torrent's bencoded info
//! dictionary, and `<dir>/<info hash in hex>/pieces/<index>` each piece.

use std::collections::{HashMap, HashSet};
use std::ops::Range;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};

use bytes::Bytes;
use futures::FutureExt;
use futures::future::BoxFuture;

use crate::cache_duty::{CacheSink, Torrent};
use crate::engine::lock;

/// What a folder cache asks the companion to fetch beyond what is played.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Want {
    /// Only what is played is kept.
    Nothing,
    /// The pieces of the playing file it lacks.
    PlayingFile,
    /// Every piece of the torrent it lacks.
    Everything,
}

/// A cache that is a folder.
pub struct DirSink {
    inner: Arc<Inner>,
}
struct Inner {
    dir: PathBuf,
    want: Want,
    torrents: Mutex<HashMap<[u8; 20], Known>>,
}
/// What is known of one torrent once a stream of it has started.
struct Known {
    piece_len: u32,
    total_pieces: u32,
    /// The torrent's length in bytes: the last piece is what is left of it.
    len: u64,
    /// The pieces of the playing file.
    playing: Range<u32>,
    held: HashSet<u32>,
}
impl Known {
    fn piece_bytes(&self, piece: u32) -> u64 {
        let start = u64::from(piece) * u64::from(self.piece_len);
        self.len
            .saturating_sub(start)
            .min(u64::from(self.piece_len))
    }
    /// The pieces of `range` that are not held, as ranges.
    fn missing(&self, range: Range<u32>) -> Vec<Range<u32>> {
        let mut missing: Vec<Range<u32>> = Vec::new();
        for piece in range.filter(|p| !self.held.contains(p)) {
            match missing.last_mut() {
                Some(last) if last.end == piece => last.end = piece + 1,
                _ => missing.push(piece..piece + 1),
            }
        }
        missing
    }
}

fn hex(info_hash: [u8; 20]) -> String {
    info_hash.iter().map(|byte| format!("{byte:02x}")).collect()
}

impl DirSink {
    /// A cache in `dir`, which is created if it is not there.
    pub fn new(dir: PathBuf, want: Want) -> std::io::Result<Self> {
        std::fs::create_dir_all(&dir)?;
        Ok(Self {
            inner: Arc::new(Inner {
                dir,
                want,
                torrents: Mutex::default(),
            }),
        })
    }
}
impl Inner {
    fn pieces_dir(&self, info_hash: [u8; 20]) -> PathBuf {
        self.dir.join(hex(info_hash)).join("pieces")
    }
    /// Reads what the torrent's folder holds: a piece counts when its file
    /// is named by its index and has exactly its length.
    fn start(&self, torrent: &Torrent) -> std::io::Result<Known> {
        let pieces_dir = self.pieces_dir(torrent.info_hash);
        std::fs::create_dir_all(&pieces_dir)?;
        let info = self.dir.join(hex(torrent.info_hash)).join("info");
        if !info.exists() {
            write_whole(&info, &torrent.info)?;
        }
        let piece_len = torrent.piece_len.max(1);
        let len = torrent
            .files
            .iter()
            .map(|file| file.offset.saturating_add(file.len))
            .max()
            .unwrap_or(0);
        let playing = torrent.files.get(torrent.playing).map_or(0..0, |file| {
            let first = file.offset / u64::from(piece_len);
            let end = (file.offset + file.len).div_ceil(u64::from(piece_len));
            first.min(u64::from(torrent.total_pieces)) as u32
                ..end.min(u64::from(torrent.total_pieces)) as u32
        });
        let mut known = Known {
            piece_len,
            total_pieces: torrent.total_pieces,
            len,
            playing,
            held: HashSet::new(),
        };
        for entry in std::fs::read_dir(&pieces_dir)?.flatten() {
            let Some(piece) = entry
                .file_name()
                .to_str()
                .and_then(|n| n.parse::<u32>().ok())
            else {
                continue;
            };
            let whole = entry
                .metadata()
                .is_ok_and(|meta| meta.is_file() && meta.len() == known.piece_bytes(piece));
            if piece < known.total_pieces && whole {
                known.held.insert(piece);
            }
        }
        Ok(known)
    }
}
/// Writes a file under a temporary name and renames it, so that a file with
/// its final name is always whole.
fn write_whole(path: &Path, data: &[u8]) -> std::io::Result<()> {
    let mut partial = path.as_os_str().to_owned();
    partial.push(".part");
    let partial = PathBuf::from(partial);
    std::fs::write(&partial, data)?;
    std::fs::rename(&partial, path)
}

impl CacheSink for DirSink {
    fn started(&self, torrent: &Torrent) {
        // A folder that cannot be read holds nothing and wants nothing; the
        // puts will say what is wrong.
        if let Ok(known) = self.inner.start(torrent) {
            lock(&self.inner.torrents).insert(torrent.info_hash, known);
        }
    }
    fn wanted(&self, info_hash: [u8; 20]) -> Vec<Range<u32>> {
        let torrents = lock(&self.inner.torrents);
        let Some(known) = torrents.get(&info_hash) else {
            return Vec::new();
        };
        match self.inner.want {
            Want::Nothing => Vec::new(),
            Want::PlayingFile => known.missing(known.playing.clone()),
            Want::Everything => known.missing(0..known.total_pieces),
        }
    }
    fn has(&self, info_hash: [u8; 20], piece: u32) -> bool {
        lock(&self.inner.torrents)
            .get(&info_hash)
            .is_some_and(|known| known.held.contains(&piece))
    }
    fn put(
        &self,
        info_hash: [u8; 20],
        piece: u32,
        data: Bytes,
    ) -> BoxFuture<'static, anyhow::Result<()>> {
        let inner = self.inner.clone();
        async move {
            {
                let torrents = lock(&inner.torrents);
                let known = torrents
                    .get(&info_hash)
                    .ok_or_else(|| anyhow::anyhow!("the cache was not told of this torrent"))?;
                anyhow::ensure!(
                    piece < known.total_pieces,
                    "the piece is not in the torrent"
                );
                anyhow::ensure!(
                    data.len() as u64 == known.piece_bytes(piece),
                    "the piece has the wrong length"
                );
            }
            let path = inner.pieces_dir(info_hash).join(piece.to_string());
            tokio::task::spawn_blocking(move || write_whole(&path, &data)).await??;
            if let Some(known) = lock(&inner.torrents).get_mut(&info_hash) {
                known.held.insert(piece);
            }
            Ok(())
        }
        .boxed()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::cache_duty::{CacheSink, Torrent, TorrentFile};

    const HASH: [u8; 20] = [0xab; 20];
    /// Two files of 16 and 22 bytes in pieces of 4: ten pieces, the last of
    /// them 2 bytes. The second file, pieces 4 to 9, is the one playing.
    fn torrent() -> Torrent {
        Torrent {
            info_hash: HASH,
            info: Bytes::from_static(b"d4:name1:xe"),
            piece_len: 4,
            total_pieces: 10,
            files: vec![
                TorrentFile {
                    name: "a".into(),
                    offset: 0,
                    len: 16,
                },
                TorrentFile {
                    name: "b".into(),
                    offset: 16,
                    len: 22,
                },
            ],
            playing: 1,
        }
    }
    fn folder(dir: &std::path::Path) -> PathBuf {
        dir.join("ab".repeat(20))
    }

    #[tokio::test]
    async fn a_piece_put_is_on_disk_and_held() {
        let dir = tempfile::tempdir().unwrap();
        let sink = DirSink::new(dir.path().into(), Want::Nothing).unwrap();
        sink.started(&torrent());
        assert!(!sink.has(HASH, 5));
        sink.put(HASH, 5, Bytes::from_static(b"wxyz"))
            .await
            .unwrap();
        assert!(sink.has(HASH, 5));
        let folder = folder(dir.path());
        assert_eq!(std::fs::read(folder.join("pieces/5")).unwrap(), b"wxyz");
        assert_eq!(std::fs::read(folder.join("info")).unwrap(), b"d4:name1:xe");
        // Nothing half-written is left behind.
        let names: Vec<_> = std::fs::read_dir(folder.join("pieces"))
            .unwrap()
            .map(|e| e.unwrap().file_name())
            .collect();
        assert_eq!(names, ["5"]);
    }
    #[tokio::test]
    async fn a_piece_of_the_wrong_length_or_of_an_unknown_torrent_is_refused() {
        let dir = tempfile::tempdir().unwrap();
        let sink = DirSink::new(dir.path().into(), Want::Nothing).unwrap();
        assert!(
            sink.put(HASH, 5, Bytes::from_static(b"wxyz"))
                .await
                .is_err()
        );
        sink.started(&torrent());
        assert!(sink.put(HASH, 5, Bytes::from_static(b"wxy")).await.is_err());
        assert!(
            sink.put(HASH, 10, Bytes::from_static(b"wxyz"))
                .await
                .is_err()
        );
        // The last piece is the short one.
        sink.put(HASH, 9, Bytes::from_static(b"wx")).await.unwrap();
        assert!(!sink.has(HASH, 5) && sink.has(HASH, 9));
    }
    #[tokio::test]
    async fn what_a_folder_already_holds_is_known_at_the_next_start() {
        let dir = tempfile::tempdir().unwrap();
        let first = DirSink::new(dir.path().into(), Want::Nothing).unwrap();
        first.started(&torrent());
        first
            .put(HASH, 5, Bytes::from_static(b"wxyz"))
            .await
            .unwrap();
        // A half-written piece, and one cut short: neither is held.
        let pieces = folder(dir.path()).join("pieces");
        std::fs::write(pieces.join("6.part"), b"wxyz").unwrap();
        std::fs::write(pieces.join("7"), b"wx").unwrap();

        let second = DirSink::new(dir.path().into(), Want::Nothing).unwrap();
        assert!(!second.has(HASH, 5));
        second.started(&torrent());
        assert!(second.has(HASH, 5));
        assert!(!second.has(HASH, 6) && !second.has(HASH, 7));
    }
    #[tokio::test]
    async fn it_wants_nothing_the_playing_file_or_everything_it_lacks() {
        let dir = tempfile::tempdir().unwrap();
        let wants = |want| {
            let sink = DirSink::new(dir.path().into(), want).unwrap();
            sink.started(&torrent());
            sink
        };
        let all = wants(Want::Everything);
        all.put(HASH, 1, Bytes::from_static(b"wxyz")).await.unwrap();
        all.put(HASH, 5, Bytes::from_static(b"wxyz")).await.unwrap();
        all.put(HASH, 6, Bytes::from_static(b"wxyz")).await.unwrap();
        assert_eq!(all.wanted(HASH), [0..1, 2..5, 7..10]);
        assert_eq!(wants(Want::PlayingFile).wanted(HASH), [4..5, 7..10]);
        assert!(wants(Want::Nothing).wanted(HASH).is_empty());
        // A torrent it was never told about: nothing is known, nothing wanted.
        assert!(all.wanted([0; 20]).is_empty());
    }
}
