//! What the tracker answers say: the peers they name, per info hash.
//!
//! Before the metadata arrives the engine exposes nothing per torrent, so the
//! tracker answers are read here, on their way from the transport's tracker
//! fetch to the engine. Nothing here logs an address, a URL or an info hash.

use std::collections::{HashMap, HashSet};
use std::net::{IpAddr, Ipv4Addr, Ipv6Addr, SocketAddr};
use std::sync::{Arc, Mutex};

use bencode::BencodeValue;
use futures::FutureExt;
use futures::future::BoxFuture;
use librqbit::{BoxPeerStream, PeerConnector, TrackerFetch};

use crate::engine::lock;

pub(crate) type InfoHash = [u8; 20];

/// What is known of the peers of each watched info hash: the distinct
/// addresses trackers named, and whether a connection to one ever succeeded.
/// Beside it, every address the connector has been asked to dial while any
/// hash is watched, for the audit that checks none of them was reached
/// outside the transport.
#[derive(Clone, Default)]
pub(crate) struct PeerBook(
    Arc<Mutex<HashMap<InfoHash, Peers>>>,
    Arc<Mutex<HashSet<SocketAddr>>>,
);

#[derive(Default)]
struct Peers {
    named: HashSet<SocketAddr>,
    connected: bool,
}

impl PeerBook {
    pub(crate) fn watch(&self, info_hash: InfoHash) {
        lock(&self.0).entry(info_hash).or_default();
    }

    pub(crate) fn forget(&self, info_hash: &InfoHash) {
        let mut watched = lock(&self.0);
        watched.remove(info_hash);
        // Peer addresses are not kept once nothing is streaming.
        if watched.is_empty() {
            lock(&self.1).clear();
        }
    }

    /// Every address the connector has been asked to dial.
    pub(crate) fn dialled(&self) -> Vec<SocketAddr> {
        lock(&self.1).iter().copied().collect()
    }

    /// The distinct addresses trackers named for this hash.
    pub(crate) fn count(&self, info_hash: &InfoHash) -> u32 {
        lock(&self.0)
            .get(info_hash)
            .map_or(0, |peers| peers.named.len().try_into().unwrap_or(u32::MAX))
    }

    /// Whether a connection to an address named for this hash ever
    /// succeeded. Through Tor this means an exit reached the peer; it does
    /// not mean the peer answered.
    pub(crate) fn connected(&self, info_hash: &InfoHash) -> bool {
        lock(&self.0)
            .get(info_hash)
            .is_some_and(|peers| peers.connected)
    }

    fn record(&self, info_hash: &InfoHash, found: Vec<SocketAddr>) {
        if let Some(peers) = lock(&self.0).get_mut(info_hash) {
            peers.named.extend(found);
        }
    }

    /// Marks every watched hash that was named `addr` as connected.
    fn record_connection(&self, addr: SocketAddr) {
        for peers in lock(&self.0).values_mut() {
            if peers.named.contains(&addr) {
                peers.connected = true;
            }
        }
    }

    /// The transport's tracker fetch, recording the peers of every answer.
    pub(crate) fn counting(&self, inner: TrackerFetch) -> TrackerFetch {
        let book = self.clone();
        Arc::new(move |url: url::Url| {
            let info_hash = announce_info_hash(&url);
            let answer = inner(url);
            let book = book.clone();
            async move {
                let body = answer.await?;
                if let Some(info_hash) = info_hash {
                    book.record(&info_hash, tracker_peers(&body));
                }
                Ok(body)
            }
            .boxed()
        })
    }

    /// The transport's connector, recording every connection that succeeds.
    pub(crate) fn connecting(&self, inner: Arc<dyn PeerConnector>) -> Arc<dyn PeerConnector> {
        Arc::new(Connecting {
            book: self.clone(),
            inner,
        })
    }
}

struct Connecting {
    book: PeerBook,
    inner: Arc<dyn PeerConnector>,
}

impl PeerConnector for Connecting {
    fn connect(&self, addr: SocketAddr) -> BoxFuture<'static, std::io::Result<BoxPeerStream>> {
        lock(&self.book.1).insert(addr);
        let answer = self.inner.connect(addr);
        let book = self.book.clone();
        async move {
            let stream = answer.await?;
            book.record_connection(addr);
            Ok(stream)
        }
        .boxed()
    }
}

/// The `info_hash` parameter of an announce URL (raw bytes, percent-encoded).
fn announce_info_hash(url: &url::Url) -> Option<InfoHash> {
    let value = url
        .query()?
        .split('&')
        .find_map(|pair| pair.strip_prefix("info_hash="))?;
    let bytes = value.as_bytes();
    let mut out = Vec::with_capacity(20);
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'%' {
            let hex = std::str::from_utf8(bytes.get(i + 1..i + 3)?).ok()?;
            out.push(u8::from_str_radix(hex, 16).ok()?);
            i += 3;
        } else {
            out.push(bytes[i]);
            i += 1;
        }
    }
    out.try_into().ok()
}

type Value<'a> = BencodeValue<&'a [u8]>;

/// The peer addresses of a tracker answer: `peers` (compact IPv4, or a list
/// of `{ip, port}` dictionaries) and `peers6` (compact IPv6). An unreadable
/// answer names none.
fn tracker_peers(body: &[u8]) -> Vec<SocketAddr> {
    let Ok((BencodeValue::Dict(items), _)) = bencode::from_bytes_with_rest::<Value<'_>>(body)
    else {
        return Vec::new();
    };
    let mut out = Vec::new();
    match items.get(&b"peers"[..]) {
        Some(BencodeValue::Bytes(data)) => {
            out.extend(data.as_chunks::<6>().0.iter().map(|c| {
                let ip = Ipv4Addr::new(c[0], c[1], c[2], c[3]);
                SocketAddr::new(IpAddr::V4(ip), u16::from_be_bytes([c[4], c[5]]))
            }));
        }
        Some(BencodeValue::List(list)) => out.extend(list.iter().filter_map(dict_peer)),
        _ => {}
    }
    if let Some(BencodeValue::Bytes(data)) = items.get(&b"peers6"[..]) {
        out.extend(data.as_chunks::<18>().0.iter().map(|c| {
            let mut octets = [0u8; 16];
            octets.copy_from_slice(&c[..16]);
            let port = u16::from_be_bytes([c[16], c[17]]);
            SocketAddr::new(IpAddr::V6(Ipv6Addr::from(octets)), port)
        }));
    }
    out
}

/// A peer given as a `{ip, port}` dictionary.
fn dict_peer(value: &Value<'_>) -> Option<SocketAddr> {
    let BencodeValue::Dict(items) = value else {
        return None;
    };
    let Some(BencodeValue::Bytes(ip)) = items.get(&b"ip"[..]) else {
        return None;
    };
    let Some(BencodeValue::Integer(port)) = items.get(&b"port"[..]) else {
        return None;
    };
    let ip = std::str::from_utf8(ip).ok()?.parse::<IpAddr>().ok()?;
    Some(SocketAddr::new(ip, u16::try_from(*port).ok()?))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_connection_counts_for_the_hashes_that_named_its_address() {
        let book = PeerBook::default();
        let (named, other) = ([1u8; 20], [2u8; 20]);
        book.watch(named);
        book.watch(other);
        let peer: SocketAddr = "192.0.2.1:6881".parse().unwrap();
        book.record(&named, vec![peer]);
        book.record_connection("192.0.2.2:6881".parse().unwrap());
        assert!(!book.connected(&named));
        book.record_connection(peer);
        assert!(book.connected(&named));
        assert!(!book.connected(&other));
        assert_eq!((book.count(&named), book.count(&other)), (1, 0));
        book.forget(&named);
        assert!(!book.connected(&named));
    }

    #[test]
    fn tracker_answers_give_their_peers() {
        let mut body = b"d8:intervali1800e5:peers12:".to_vec();
        body.extend_from_slice(&[127, 0, 0, 1, 0x1a, 0xe1, 192, 0, 2, 7, 0, 80]);
        body.extend_from_slice(b"6:peers618:");
        body.extend_from_slice(&Ipv6Addr::LOCALHOST.octets());
        body.extend_from_slice(&[0, 81]);
        body.push(b'e');
        assert_eq!(
            tracker_peers(&body),
            [
                "127.0.0.1:6881".parse::<SocketAddr>().unwrap(),
                "192.0.2.7:80".parse().unwrap(),
                "[::1]:81".parse().unwrap(),
            ]
        );

        let dicts = b"d8:intervali60e5:peersld2:ip9:192.0.2.14:porti6881eed2:ip3:bad4:porti1eeee";
        assert_eq!(
            tracker_peers(dicts),
            ["192.0.2.1:6881".parse::<SocketAddr>().unwrap()]
        );

        assert!(tracker_peers(b"d14:failure reason3:nope").is_empty());
        assert!(tracker_peers(b"5:peers").is_empty());
        assert!(tracker_peers(b"d5:peers999:").is_empty());
        assert!(tracker_peers(b"").is_empty());
    }

    #[test]
    fn the_info_hash_is_read_from_an_announce_url() {
        let hash: InfoHash = core::array::from_fn(|i| if i == 0 { b'A' } else { i as u8 * 13 });
        let encoded: String = hash.iter().map(|b| format!("%{b:02X}")).collect();
        let url: url::Url =
            format!("http://t.example/announce?info_hash={encoded}&peer_id=x&port=1&passkey=abc")
                .parse()
                .unwrap();
        assert_eq!(announce_info_hash(&url), Some(hash));

        // Unreserved bytes may be left unencoded.
        let url: url::Url = format!("http://t.example/a?info_hash=AAAAAAAAAAAAAAAAAAA{}", "%00")
            .parse()
            .unwrap();
        let mut expected = [b'A'; 20];
        expected[19] = 0;
        assert_eq!(announce_info_hash(&url), Some(expected));

        let short: url::Url = "http://t.example/a?info_hash=%01".parse().unwrap();
        assert_eq!(announce_info_hash(&short), None);
        let none: url::Url = "http://t.example/a?x=1".parse().unwrap();
        assert_eq!(announce_info_hash(&none), None);
    }
}
