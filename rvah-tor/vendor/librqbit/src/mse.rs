//! The encrypted peer handshake (message stream encryption), both sides.
//!
//! What the other clients speak when they are set to prefer or to require
//! an encrypted connection: a Diffie-Hellman exchange over a fixed 768-bit
//! prime, the torrent's info hash as the key both sides must know, and RC4
//! over what follows, or plain text when the two agree on that. A peer set
//! to require it closes a connection that begins with the plain handshake.
//!
//! The dialling side sends its public key and padding, then, encrypted: a
//! check value of eight zero bytes, the ways it can carry on, and what it
//! has to say first (the plain handshake). The answering side finds the torrent from a hash of its
//! info hash, and answers the check value and the way it selects.

use std::io::{self, IoSliceMut};
use std::pin::Pin;
use std::sync::LazyLock;
use std::task::{Context, Poll, ready};

use num_bigint::BigUint;
use sha1w::ISha1;
use tokio::io::{AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt};

use crate::type_aliases::{BoxAsyncReadVectored, BoxAsyncWrite};
use crate::vectored_traits::AsyncReadVectored;

/// How a session treats the encrypted handshake.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub enum Encryption {
    /// Dial in plain text; answer whichever a peer speaks.
    #[default]
    Allowed,
    /// Dial in plain text, and once more encrypted when the peer hangs up
    /// on that, as one set to require encryption does; answer whichever a
    /// peer speaks.
    WhenRefused,
    /// Encrypted only: a peer is dialled encrypted, and one that dials in
    /// plain text is turned away.
    Required,
    /// Plain text only, in and out: the encrypted handshake is not spoken.
    Off,
}

/// Carrying on in plain text, and in RC4: the two bits of what a dial
/// offers and of what its answer selects.
pub(crate) const PLAIN: u32 = 1;
pub(crate) const RC4: u32 = 2;

/// The most padding either side may send.
const MAX_PAD: usize = 512;
/// How a plain handshake begins.
const PLAIN_HANDSHAKE: &[u8; 20] = b"\x13BitTorrent protocol";

static PRIME: LazyLock<BigUint> = LazyLock::new(|| {
    BigUint::parse_bytes(
        b"FFFFFFFFFFFFFFFFC90FDAA22168C234C4C6628B80DC1CD129024E088A67CC74\
          020BBEA63B139B22514A08798E3404DDEF9519B3CD3A431B302B0A6DF25F1437\
          4FE1356D6D51C245E485B576625E7EC6F44C42E9A63A36210000000000090563",
        16,
    )
    .expect("the prime is written in hex")
});

/// The RC4 stream cipher.
pub(crate) struct Rc4 {
    s: [u8; 256],
    i: u8,
    j: u8,
}

impl Rc4 {
    pub(crate) fn new(key: &[u8]) -> Self {
        let mut s = [0u8; 256];
        for (v, n) in s.iter_mut().zip(0u8..=255) {
            *v = n;
        }
        let mut j = 0u8;
        for i in 0..256 {
            j = j.wrapping_add(s[i]).wrapping_add(key[i % key.len()]);
            s.swap(i, j as usize);
        }
        Self { s, i: 0, j: 0 }
    }

    /// As the handshake uses it: the first 1024 bytes of the key stream are
    /// thrown away.
    fn discarding(key: &[u8]) -> Self {
        let mut rc4 = Self::new(key);
        rc4.apply(&mut [0u8; 1024]);
        rc4
    }

    /// Encrypts, or decrypts, `data` in place.
    pub(crate) fn apply(&mut self, data: &mut [u8]) {
        for byte in data {
            self.i = self.i.wrapping_add(1);
            self.j = self.j.wrapping_add(self.s[self.i as usize]);
            self.s.swap(self.i as usize, self.j as usize);
            let k = self.s[self.i as usize].wrapping_add(self.s[self.j as usize]);
            *byte ^= self.s[k as usize];
        }
    }
}

/// SHA-1 over `parts`, one after the other.
pub(crate) fn hash(parts: &[&[u8]]) -> [u8; 20] {
    let mut h = sha1w::Sha1::new();
    for part in parts {
        h.update(part);
    }
    h.finish()
}

/// A number as the 96 bytes the handshake carries.
fn bytes_96(n: &BigUint) -> [u8; 96] {
    let bytes = n.to_bytes_be();
    let mut out = [0u8; 96];
    out[96 - bytes.len()..].copy_from_slice(&bytes);
    out
}

/// One side's half of the key exchange.
struct Secret {
    x: BigUint,
    public: [u8; 96],
}

impl Secret {
    fn new() -> Self {
        // 160 bits, as the protocol asks.
        let x = BigUint::from_bytes_be(&rand::random::<[u8; 20]>());
        let public = bytes_96(&BigUint::from(2u8).modpow(&x, &PRIME));
        Self { x, public }
    }

    fn shared(&self, theirs: &[u8; 96]) -> [u8; 96] {
        bytes_96(&BigUint::from_bytes_be(theirs).modpow(&self.x, &PRIME))
    }
}

fn padding() -> Vec<u8> {
    use rand::RngExt;
    let mut rng = rand::rng();
    let len = rng.random_range(0..=MAX_PAD);
    (0..len).map(|_| rng.random()).collect()
}

fn failed(what: &'static str) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, what)
}

/// Reads on until the stream has given `mark`, which must end within
/// `within` bytes: how either side finds where the other's padding ends.
async fn read_past(
    read: &mut BoxAsyncReadVectored,
    mark: &[u8],
    within: usize,
) -> io::Result<()> {
    let mut seen = Vec::with_capacity(mark.len());
    let mut byte = [0u8; 1];
    for _ in 0..within {
        read.read_exact(&mut byte).await?;
        seen.push(byte[0]);
        if seen.len() > mark.len() {
            seen.remove(0);
        }
        if seen == mark {
            return Ok(());
        }
    }
    Err(failed("the encrypted handshake's mark did not come"))
}

/// A connection after the handshake: its two halves, to read and write as
/// before, and whether what follows is carried in RC4.
pub(crate) struct Established {
    pub read: BoxAsyncReadVectored,
    pub write: BoxAsyncWrite,
    pub encrypted: bool,
}

/// The dialling side: the handshake for the torrent `info_hash` over a
/// connection just opened. `initial` is what the dialling side has to say
/// first (the plain handshake): it travels inside this one, encrypted, and
/// saves the round trip of sending it afterwards. Fails when the peer does
/// not speak it, does not hold the torrent, or selects a way that was not
/// offered.
pub(crate) async fn initiate(
    mut read: BoxAsyncReadVectored,
    mut write: BoxAsyncWrite,
    info_hash: [u8; 20],
    initial: &[u8],
) -> io::Result<Established> {
    let initial_len = u16::try_from(initial.len())
        .map_err(|_| failed("too much to say first in an encrypted handshake"))?;
    let me = Secret::new();
    let mut first = me.public.to_vec();
    first.extend(padding());
    write.write_all(&first).await?;
    write.flush().await?;

    let mut theirs = [0u8; 96];
    read.read_exact(&mut theirs).await?;
    let secret = me.shared(&theirs);
    let mut enc = Rc4::discarding(&hash(&[b"keyA", &secret, &info_hash]));
    let mut dec = Rc4::discarding(&hash(&[b"keyB", &secret, &info_hash]));

    let mut second = hash(&[b"req1", &secret]).to_vec();
    let req2 = hash(&[b"req2", &info_hash]);
    let req3 = hash(&[b"req3", &secret]);
    second.extend(req2.iter().zip(req3).map(|(a, b)| a ^ b));
    // The check value, what is offered, no padding, and what is said first.
    let mut offer = vec![0u8; 8 + 4 + 2 + 2];
    offer[8..12].copy_from_slice(&(PLAIN | RC4).to_be_bytes());
    offer[14..16].copy_from_slice(&initial_len.to_be_bytes());
    offer.extend_from_slice(initial);
    enc.apply(&mut offer);
    second.extend(offer);
    write.write_all(&second).await?;
    write.flush().await?;

    // The answer follows the peer's padding: found by its check value,
    // eight zero bytes as its cipher writes them.
    let mut mark = [0u8; 8];
    dec.apply(&mut mark);
    read_past(&mut read, &mark, MAX_PAD + mark.len()).await?;
    let mut selected = [0u8; 4 + 2];
    read.read_exact(&mut selected).await?;
    dec.apply(&mut selected);
    let select = u32::from_be_bytes([selected[0], selected[1], selected[2], selected[3]]);
    let pad = usize::from(u16::from_be_bytes([selected[4], selected[5]]));
    if pad > MAX_PAD {
        return Err(failed("more padding than the encrypted handshake allows"));
    }
    let mut padding = vec![0u8; pad];
    read.read_exact(&mut padding).await?;
    dec.apply(&mut padding);

    match select {
        RC4 => Ok(Established {
            read: Box::new(Decrypting { inner: read, rc4: dec }),
            write: Box::new(Encrypting::new(write, enc)),
            encrypted: true,
        }),
        PLAIN => Ok(Established {
            read,
            write,
            encrypted: false,
        }),
        _ => Err(failed("the peer selected a way that was not offered")),
    }
}

/// What an answering side that requires encryption selects of the ways
/// offered: RC4, or nothing.
pub(crate) fn choose_rc4(offered: u32) -> Option<u32> {
    (offered & RC4 != 0).then_some(RC4)
}

/// What an answering side that only allows encryption selects: plain text
/// after the handshake when that is offered (the handshake has done what it
/// is for, and nothing is spent on a cipher), RC4 otherwise.
pub(crate) fn choose_plain(offered: u32) -> Option<u32> {
    if offered & PLAIN != 0 {
        Some(PLAIN)
    } else {
        choose_rc4(offered)
    }
}

/// The answering side: takes an incoming connection as it begins, a plain
/// handshake or an encrypted one. `known` gives the info hash whose
/// `hash("req2", info_hash)` it is handed, for a torrent held here.
pub(crate) async fn accept(
    read: BoxAsyncReadVectored,
    write: BoxAsyncWrite,
    policy: Encryption,
    known: &(dyn Fn(&[u8; 20]) -> Option<[u8; 20]> + Send + Sync),
) -> io::Result<Established> {
    let choose = if policy == Encryption::Required {
        choose_rc4
    } else {
        choose_plain
    };
    accept_choosing(read, write, policy, known, choose).await
}

pub(crate) async fn accept_choosing(
    mut read: BoxAsyncReadVectored,
    mut write: BoxAsyncWrite,
    policy: Encryption,
    known: &(dyn Fn(&[u8; 20]) -> Option<[u8; 20]> + Send + Sync),
    choose: fn(u32) -> Option<u32>,
) -> io::Result<Established> {
    let mut first = [0u8; 20];
    read.read_exact(&mut first).await?;
    let plain = &first == PLAIN_HANDSHAKE;
    // A session that does not speak it hands on what came, as it always did.
    if plain || policy == Encryption::Off {
        if plain && policy == Encryption::Required {
            return Err(failed("a plain handshake, where encryption is required"));
        }
        return Ok(Established {
            read: Box::new(Prefixed::new(first.to_vec(), read)),
            write,
            encrypted: false,
        });
    }

    let mut theirs = [0u8; 96];
    theirs[..20].copy_from_slice(&first);
    read.read_exact(&mut theirs[20..]).await?;
    let me = Secret::new();
    let mut answer = me.public.to_vec();
    answer.extend(padding());
    write.write_all(&answer).await?;
    write.flush().await?;
    let secret = me.shared(&theirs);

    let req1 = hash(&[b"req1", &secret]);
    read_past(&mut read, &req1, MAX_PAD + req1.len()).await?;
    let mut which = [0u8; 20];
    read.read_exact(&mut which).await?;
    let req3 = hash(&[b"req3", &secret]);
    for (byte, mask) in which.iter_mut().zip(req3) {
        *byte ^= mask;
    }
    let info_hash = known(&which).ok_or_else(|| failed("a torrent that is not held here"))?;
    let mut dec = Rc4::discarding(&hash(&[b"keyA", &secret, &info_hash]));
    let mut enc = Rc4::discarding(&hash(&[b"keyB", &secret, &info_hash]));

    let mut offer = [0u8; 8 + 4 + 2];
    read.read_exact(&mut offer).await?;
    dec.apply(&mut offer);
    if offer[..8] != [0u8; 8] {
        return Err(failed("the encrypted handshake's check value is wrong"));
    }
    let offered = u32::from_be_bytes([offer[8], offer[9], offer[10], offer[11]]);
    let pad = usize::from(u16::from_be_bytes([offer[12], offer[13]]));
    if pad > MAX_PAD {
        return Err(failed("more padding than the encrypted handshake allows"));
    }
    let mut padding = vec![0u8; pad];
    read.read_exact(&mut padding).await?;
    dec.apply(&mut padding);
    let mut len = [0u8; 2];
    read.read_exact(&mut len).await?;
    dec.apply(&mut len);
    // The initial payload: the start of what the dialling side has to say.
    let mut initial = vec![0u8; usize::from(u16::from_be_bytes(len))];
    read.read_exact(&mut initial).await?;
    dec.apply(&mut initial);

    let select = choose(offered)
        .filter(|select| offered & select != 0)
        .filter(|select| *select == RC4 || policy != Encryption::Required)
        .ok_or_else(|| failed("no way to carry on that both sides take"))?;
    let mut selected = [0u8; 8 + 4 + 2];
    selected[8..12].copy_from_slice(&select.to_be_bytes());
    enc.apply(&mut selected);
    write.write_all(&selected).await?;
    write.flush().await?;

    if select == RC4 {
        let decrypting: BoxAsyncReadVectored = Box::new(Decrypting { inner: read, rc4: dec });
        Ok(Established {
            read: Box::new(Prefixed::new(initial, decrypting)),
            write: Box::new(Encrypting::new(write, enc)),
            encrypted: true,
        })
    } else {
        Ok(Established {
            read: Box::new(Prefixed::new(initial, read)),
            write,
            encrypted: false,
        })
    }
}

/// A stream whose first bytes were read already and are given again.
struct Prefixed {
    prefix: Vec<u8>,
    at: usize,
    inner: BoxAsyncReadVectored,
}

impl Prefixed {
    fn new(prefix: Vec<u8>, inner: BoxAsyncReadVectored) -> Self {
        Self { prefix, at: 0, inner }
    }

    /// Copies what is left of the prefix into `into`; how many bytes.
    fn give(&mut self, into: &mut [u8]) -> usize {
        let n = into.len().min(self.prefix.len() - self.at);
        into[..n].copy_from_slice(&self.prefix[self.at..self.at + n]);
        self.at += n;
        n
    }
}

impl AsyncRead for Prefixed {
    fn poll_read(
        mut self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        buf: &mut tokio::io::ReadBuf<'_>,
    ) -> Poll<io::Result<()>> {
        if self.at < self.prefix.len() {
            let n = {
                let this = &mut *self;
                let room = buf.initialize_unfilled();
                this.give(room)
            };
            buf.advance(n);
            return Poll::Ready(Ok(()));
        }
        Pin::new(&mut self.inner).poll_read(cx, buf)
    }
}

impl AsyncReadVectored for Prefixed {
    fn poll_read_vectored(
        mut self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        vec: &mut [IoSliceMut<'_>],
    ) -> Poll<io::Result<usize>> {
        if self.at < self.prefix.len() {
            let this = &mut *self;
            let mut n = 0;
            for slice in vec.iter_mut() {
                n += this.give(slice);
                if this.at == this.prefix.len() {
                    break;
                }
            }
            return Poll::Ready(Ok(n));
        }
        Pin::new(&mut self.inner).poll_read_vectored(cx, vec)
    }
}

/// A stream whose bytes are decrypted as they are read.
struct Decrypting {
    inner: BoxAsyncReadVectored,
    rc4: Rc4,
}

impl AsyncRead for Decrypting {
    fn poll_read(
        mut self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        buf: &mut tokio::io::ReadBuf<'_>,
    ) -> Poll<io::Result<()>> {
        let before = buf.filled().len();
        ready!(Pin::new(&mut self.inner).poll_read(cx, buf))?;
        self.rc4.apply(&mut buf.filled_mut()[before..]);
        Poll::Ready(Ok(()))
    }
}

impl AsyncReadVectored for Decrypting {
    fn poll_read_vectored(
        mut self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        vec: &mut [IoSliceMut<'_>],
    ) -> Poll<io::Result<usize>> {
        let n = ready!(Pin::new(&mut self.inner).poll_read_vectored(cx, vec))?;
        let mut left = n;
        for slice in vec.iter_mut() {
            let take = left.min(slice.len());
            self.rc4.apply(&mut slice[..take]);
            left -= take;
            if left == 0 {
                break;
            }
        }
        Poll::Ready(Ok(n))
    }
}

/// A stream whose bytes are encrypted as they are written.
///
/// The cipher moves on with every byte it is given, so a buffer is
/// encrypted once and then written out whole: a write is reported done
/// only when all of it is with the stream below. The engine writes a
/// message and then waits for the answer; bytes kept here for a later call
/// would never leave. A write that returns `Pending` is called again with
/// the same buffer, as the `AsyncWrite` contract has it.
struct Encrypting {
    inner: BoxAsyncWrite,
    rc4: Rc4,
    /// Encrypted bytes the stream below has not taken yet, from `sent` on.
    pending: Vec<u8>,
    sent: usize,
    /// The length of the buffer `pending` was made from, until its write
    /// has been reported.
    claim: Option<usize>,
}

impl Encrypting {
    fn new(inner: BoxAsyncWrite, rc4: Rc4) -> Self {
        Self {
            inner,
            rc4,
            pending: Vec::new(),
            sent: 0,
            claim: None,
        }
    }

    fn poll_drain(&mut self, cx: &mut Context<'_>) -> Poll<io::Result<()>> {
        while self.sent < self.pending.len() {
            let n = ready!(Pin::new(&mut self.inner).poll_write(cx, &self.pending[self.sent..]))?;
            if n == 0 {
                return Poll::Ready(Err(io::ErrorKind::WriteZero.into()));
            }
            self.sent += n;
        }
        self.pending.clear();
        self.sent = 0;
        Poll::Ready(Ok(()))
    }
}

impl AsyncWrite for Encrypting {
    fn poll_write(
        mut self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        buf: &[u8],
    ) -> Poll<io::Result<usize>> {
        if self.claim.is_none() {
            let mut encrypted = buf.to_vec();
            self.rc4.apply(&mut encrypted);
            self.pending = encrypted;
            self.sent = 0;
            self.claim = Some(buf.len());
        }
        ready!(self.poll_drain(cx))?;
        let written = self.claim.take().unwrap_or(0);
        Poll::Ready(Ok(written.min(buf.len())))
    }

    fn poll_flush(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<io::Result<()>> {
        ready!(self.poll_drain(cx))?;
        Pin::new(&mut self.inner).poll_flush(cx)
    }

    fn poll_shutdown(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<io::Result<()>> {
        ready!(self.poll_drain(cx))?;
        Pin::new(&mut self.inner).poll_shutdown(cx)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use tokio::io::{AsyncReadExt, AsyncWriteExt};

    fn hex(s: &str) -> Vec<u8> {
        (0..s.len())
            .step_by(2)
            .map(|i| u8::from_str_radix(&s[i..i + 2], 16).unwrap())
            .collect()
    }

    #[test]
    fn rc4_gives_the_published_vectors() {
        for (key, plain, cipher) in [
            ("Key", "Plaintext", "BBF316E8D940AF0AD3"),
            ("Wiki", "pedia", "1021BF0420"),
            ("Secret", "Attack at dawn", "45A01F645FC35B383552544B9BF5"),
        ] {
            let mut data = plain.as_bytes().to_vec();
            Rc4::new(key.as_bytes()).apply(&mut data);
            assert_eq!(data, hex(cipher), "{key}");
        }
    }

    #[test]
    fn both_sides_come_to_the_same_secret() {
        let (a, b) = (Secret::new(), Secret::new());
        assert_ne!(a.public, b.public);
        assert_eq!(a.shared(&b.public), b.shared(&a.public));
    }

    const TORRENT: [u8; 20] = *b"0123456789abcdefghij";

    fn known(req2: &[u8; 20]) -> Option<[u8; 20]> {
        (*req2 == hash(&[b"req2", &TORRENT])).then_some(TORRENT)
    }

    /// The two ends of a connection in memory, as the engine holds them.
    fn pair() -> (
        (BoxAsyncReadVectored, BoxAsyncWrite),
        (BoxAsyncReadVectored, BoxAsyncWrite),
    ) {
        use crate::vectored_traits::AsyncReadVectoredIntoCompat;
        let (a, b) = tokio::io::duplex(64 << 10);
        let (ar, aw) = tokio::io::split(a);
        let (br, bw) = tokio::io::split(b);
        (
            (Box::new(ar.into_vectored_compat()), Box::new(aw)),
            (Box::new(br.into_vectored_compat()), Box::new(bw)),
        )
    }

    async fn talk(policy: Encryption, select: fn(u32) -> Option<u32>) -> (bool, bool) {
        let ((ar, aw), (br, bw)) = pair();
        let answering =
            tokio::spawn(async move { accept_choosing(br, bw, policy, &known, select).await });
        // What the dialling side has to say first travels inside the
        // handshake, and is the first thing the answering side reads.
        let first = b"the plain handshake goes here";
        let mut dialled = initiate(ar, aw, TORRENT, first).await.unwrap();
        let mut answered = answering.await.unwrap().unwrap();
        let mut heard = vec![0u8; first.len()];
        answered.read.read_exact(&mut heard).await.unwrap();
        assert_eq!(&heard, first);
        // What one side writes the other reads, both ways, more than once.
        for round in 0..3u8 {
            let said = vec![round; 5000];
            dialled.write.write_all(&said).await.unwrap();
            dialled.write.flush().await.unwrap();
            let mut heard = vec![0u8; said.len()];
            answered.read.read_exact(&mut heard).await.unwrap();
            assert_eq!(heard, said);
            let back = vec![round ^ 0xff; 3000];
            answered.write.write_all(&back).await.unwrap();
            answered.write.flush().await.unwrap();
            let mut heard = vec![0u8; back.len()];
            dialled.read.read_exact(&mut heard).await.unwrap();
            assert_eq!(heard, back);
        }
        (dialled.encrypted, answered.encrypted)
    }

    #[tokio::test]
    async fn a_dial_and_its_answer_carry_on_in_rc4_when_that_is_selected() {
        assert_eq!(talk(Encryption::Required, choose_rc4).await, (true, true));
    }

    #[tokio::test]
    async fn they_carry_on_in_plain_text_when_the_answering_side_selects_it() {
        assert_eq!(talk(Encryption::Allowed, choose_plain).await, (false, false));
    }

    #[tokio::test]
    async fn a_plain_handshake_is_passed_on_whole_and_turned_away_where_encryption_is_required() {
        let plain = b"\x13BitTorrent protocol and then the rest of it";
        for (policy, taken) in [(Encryption::Allowed, true), (Encryption::Required, false)] {
            let ((_ar, mut aw), (br, bw)) = pair();
            aw.write_all(plain).await.unwrap();
            let answered = accept(br, bw, policy, &known).await;
            assert_eq!(answered.is_ok(), taken, "{policy:?}");
            if let Ok(mut answered) = answered {
                assert!(!answered.encrypted);
                let mut heard = vec![0u8; plain.len()];
                answered.read.read_exact(&mut heard).await.unwrap();
                assert_eq!(&heard, plain);
            }
        }
    }

    #[tokio::test]
    async fn a_dial_for_a_torrent_the_other_side_does_not_hold_fails_on_both_sides() {
        let ((ar, aw), (br, bw)) = pair();
        let answering =
            tokio::spawn(async move { accept(br, bw, Encryption::Allowed, &|_| None).await });
        assert!(initiate(ar, aw, TORRENT, b"").await.is_err());
        assert!(answering.await.unwrap().is_err());
    }

    #[tokio::test]
    async fn a_peer_that_answers_with_something_else_fails_the_dial() {
        let ((ar, aw), (mut br, mut bw)) = pair();
        tokio::spawn(async move {
            // Reads the key and answers with a key and then noise, for good.
            let mut key = [0u8; 96];
            br.read_exact(&mut key).await.unwrap();
            bw.write_all(&[7u8; 96 + 2000]).await.unwrap();
            let mut rest = Vec::new();
            let _ = br.read_to_end(&mut rest).await;
        });
        assert!(initiate(ar, aw, TORRENT, b"").await.is_err());
    }
}
