# Personal media over Veilid: design

Status: design, not yet planned. Browser path revised on 2026-11-18 after
phase 0: WebRTC now, Veilid over WebTransport later. Builds on
[portable profiles and Veilid](../../portable-profiles-and-veilid.md), which
describes what already exists.

## Why

Each person should be able to reach their own media from anywhere, the way a
paid debrid service lets them reach its files today, but served from machines
they own. A laptop at home holds the library; a small always-on device (a
Chromecast with Google TV) can fetch torrents into it; a
website lets the owner sign in from any browser and play. Veilid connects the
pieces without a public endpoint at home, and the people using it keep their
addresses private from the network.

## Goals

- Play media stored on your own library node, from a browser anywhere, with no
  port forwarding at home.
- Sign in with no account server: a passphrase unlocks a key held only by you.
- Several people, each with their own nodes and their own library. Nobody's
  media passes through or is stored on another person's machine.
- Fetch torrents on a fetcher node, through Tor, into the owner's library;
  what is fetched is the owner's responsibility.
- Show live Tor conditions while fetching, against the Tor Project's own
  published measurements.

## Non-goals

- A shared cache of torrents across users, or any node serving other people's
  content. Each person's nodes serve only that person.
- Using Veilid's DHT to store media. The DHT holds small directory records
  only; media moves node to node and is stored on the owner's library node.
- RVAH on the TV playing this library. That comes later as an add-on and a
  native Veilid adapter; the browser comes first.
- DRM, or content the owner is not entitled to.

## Anti-goals (would make it a failure even if it worked)

- A public listener at home, or any secret, media, or index on the website host.
- Many Veilid nodes run to appear as many peers to Veilid. *(The same rule
  for Tor circuits was dropped by the owner on 2026-11-23 after measuring:
  see the companion design, `2026-11-23-companion-tor-streaming-design.md`.)*
- An "account" that the server operator can read or reset.
- Video that only starts after the whole file has moved.

## What exists to build on

- `web/`: a static PWA with an in-browser Veilid node
  (`@bmv437/veilid-wasm` 0.5.6, WebSocket only, `wss://` bootstrap required
  on HTTPS), encrypted profiles in IndexedDB with WebCrypto key wrapping,
  ten-minute ECDH device pairing, DHT profile publishing, and a mock Veilid
  network for tests. Its in-browser node cannot become ready on an HTTPS page
  today (see Phase 0 results), so that part waits for WebTransport; the rest
  is reused.
- `rvah-profile`, `rvah-sync`: the encrypted profile format and its DHT
  layout (signed head, 24 KiB chunks, 512 KiB cap).
- `rvah-stream-relay`: AES-256-GCM frames of up to 48 KiB, segment digests,
  HMAC delivery receipts, RAM-only retention.
- `veilid-vc` (separate public repo, `chouithegewy/veilid-vc`): Veilid latency
  probe and a reliable file transfer over private routes (manifest by
  `app_call`, chunks by `app_message`, missing-chunk repair, a pool of routes
  published through a DHT rendezvous record).
- `shadow-peer` (separate repo): verified piece cache (WASM verifier, OPFS),
  MSE playback, WebRTC data-channel swarm with coordinator signalling. Its
  data channel and MSE playback are the starting point for the browser's
  WebRTC path.

## Constraints

- **Veilid messages.** `app_message` and `app_call` carry at most 32,768 bytes
  and cross the sender's safety route and the receiver's private route.
  Throughput through private routes was measured in phase 0 (see Phase 0
  results): far above the video tiers, so re-encoding and the WebRTC path are
  decided by the home uplink and by route failures, not by Veilid's speed.
- **Browsers and Veilid.** A web page can only open outgoing WebSocket
  connections (and, in newer browsers, WebTransport), and an HTTPS page only
  secure ones. Almost no Veilid node offers secure WebSocket, so a browser
  node on an HTTPS page cannot become ready (see Phase 0 results). Veilid has
  deprecated secure WebSocket in favour of WebTransport, which is due in its
  0.6.0 release (merged, but not released as of 2026-11-18). WebTransport
  lets a browser reach any node by IP, using a self-signed certificate pinned
  by its hash. Until then, browsers do not run Veilid.
- **The website host** (an existing small VPS) is small: 1 vCPU, about 1 GB of memory with roughly
  300 MB free, and it already serves other sites behind nginx (never restart
  nginx; `nginx -t` then reload).
- **The Chromecast** has a few GB of free storage: it is a fetcher, not a store.
  Android may stop background work; fetching runs as a foreground service.
- **Tor carries TCP only.** Over Tor a BitTorrent client has HTTP(S) trackers,
  peer exchange, TCP peers and HTTPS web seeds (BEP 19); it loses the
  mainline DHT, uTP peers and incoming connections (so it cannot seed), and
  some exit relays refuse peers' ports.
- **Browsers play** MP4/fMP4 with H.264 or AV1 video and AAC or Opus audio
  through Media Source Extensions; MKV and HEVC generally need remuxing or
  transcoding on the library node.

## Approaches considered

1. **Veilid only.** The browser pulls the video in chunks over several private
   routes at once. Most private (neither end learns the other's address), works
   behind home NAT, but its speed is unknown and may force low bitrates.
2. **Veilid to meet, WebRTC to stream.** Find each other and exchange WebRTC
   offers over Veilid, then stream over a direct data channel. Full home upload
   speed and quick seeking; the browser learns the library node's address
   (the owner's own device); some networks need a TURN relay.
3. **Both, Veilid first** *(chosen by the owner)*. Stream over Veilid; switch
   to WebRTC when Veilid cannot keep up with the video's bitrate. Keeps
   Veilid's privacy whenever it is fast enough and still guarantees playback.
   *Revised on 2026-11-18 by the owner:* for browsers, **WebRTC now, Veilid
   over WebTransport later**. Phase 0 showed that a browser on an HTTPS page
   cannot run a Veilid node today. So the browser streams over WebRTC and
   reaches Veilid only through a bridge on the website host (described
   below). Native clients (the TV add-on, later) and transfers between nodes
   use approach 3 as chosen. Browsers join it once they can run Veilid over
   WebTransport.

## Design

### Parts

| Part | Runs on | Role |
|---|---|---|
| Library node | the owner's laptop on the home LAN | stores and indexes media, prepares it for browsers, serves it |
| Fetcher node | a Chromecast with Google TV (RVAH TV app) | fetches torrents through Tor and hands them to the library node |
| Browser client | any browser at the website's address | signs in, finds the owner's nodes, plays over WebRTC |
| Bridge | the website host | lets browsers read directory records and send small encrypted messages to a library node's private route, until browsers run Veilid |
| Entry node | the website host | a public Veilid node: the bridge's Veilid access now, the browsers' entry point later |
| TURN relay | the website host | relays WebRTC media (ciphertext) only when a direct connection fails |
| Website | the website host (static files only) | serves the PWA |

Every node is a Veilid node. Browsers reach Veilid through the bridge until
they can run their own node. Library and fetcher nodes have no public
listener.

### Sign-in, with no account server *(decided)*

**A media identity, separate from the RVAH profile.** The existing RVAH
profile carries provider credentials (Real-Debrid, Trakt, API keys). None of
that is part of this system: media nodes and browsers signed in here never
receive the RVAH profile or its key. A person's **media identity** is:

- an **owner keypair**: writes the person's directory record and signs device
  authorizations; held only by the person's *full* devices (see below);
- a **media key**: encrypts the directory and authorizes nothing by itself;
- per-device **device keypairs**, one per browser or node, never shared.

**Passphrase sign-in on a new browser.** The owner keypair and media key are
stored, wrapped by a key derived from the passphrase with a memory-hard KDF
(Argon2id in WASM), in the person's sign-in record in the DHT. Signing in
reads that record by its key, carried as a **sign-in code** (the full record
key, about 90 characters: scanned as a QR code or pasted from a password
manager, not typed), derives the wrapping key and unwraps locally. A wrong
passphrase fails locally; the record holds only ciphertext. *(Call: no short,
typeable code; deriving the record key from a short code would let anyone who
guesses it find the record and attack the passphrase offline.)*

**Pairing** from an already signed-in full device (the existing ten-minute
ECDH flow) is the passphrase-free alternative.

**Recovery** uses a recovery file holding the owner keypair and media key.
There is no reset: losing both passphrase and recovery file means starting a
new identity.

**Kinds of device.**
- *Full device* (the person's own browser, signed in by passphrase, pairing,
  or recovery): holds the owner keypair, so it can add and revoke devices and
  nodes.
- *Shared-computer sign-in* (a browser that isn't the person's): a session
  only; keys stay in memory, never stored, and its authorization expires
  (default 12 hours). It cannot add or revoke anything.
- *Node* (library, fetcher): joins by pairing, gets its own device keypair and
  the media key, never the owner keypair or the passphrase.

**Device authorization.** Every device key is authorized by an entry signed
with the owner key (device public key, kind, expiry). The library node keeps
the authorized list and accepts a session only from a listed, unexpired
device. Revoking one device removes it from the list without touching any
other device; rotating the owner key is only for a lost full device.

**Until browsers run Veilid**, a browser reads the sign-in and directory
records through the bridge and writes nothing to the DHT. A browser that is a
full device signs device authorizations and revocations, then sends them
through the bridge to the library node, which applies them at once. The
directory's owner subkeys (the node list and the published authorizations)
are written by a native full device: a small owner tool on the owner's
laptop, kept apart from the library daemon. *(Call.)*

### The directory in Veilid *(the DHT holds this only)*

One record per person, encrypted with the media key, with Veilid's `SMPL`
schema so that writing is split:

- **owner subkeys** (written only with the owner keypair): the person's nodes
  (role, node public key, display name) and the signed device authorizations;
- **one member subkey range per node** (written only with that node's own
  key): its **rendezvous**, the current pool of private-route blobs,
  republished when routes die (the `veilid-vc` pattern: senders fail over
  locally to a spare before re-reading the record), and a last-seen time.

A stolen node can rewrite only its own rendezvous; readers check that the
routes it publishes lead to a node that proves its key in the session
handshake.

The library index itself is not in the DHT; the browser asks the library node
for it over a private route (through the bridge, for now).

### Library node (laptop)

A Rust daemon, Linux first:

- **Library.** A watched folder; files dropped in are indexed (title, kind,
  duration, size, codecs via `ffprobe`) and become playable. Video and audio.
- **Preparation.** Files already in browser codecs are remuxed to fragmented
  MP4 (CMAF) segments of a few seconds; others are transcoded with `ffmpeg`.
  Quality tiers (for example 1.5, 4 and 8 Mbit/s for video) let the player
  match the measured path. Preparation can run ahead in the background or
  on demand; prepared segments are cached on disk beside the library.
- **Serving.** A `MediaTransport` interface with two implementations (below).
  Requests are by item and segment number; responses are segments encrypted
  with `rvah-stream-relay` frames under a per-session key agreed at session
  start, so the bridge, the entry node and the TURN relay only ever carry
  ciphertext.
- **Receiving fetched media** from the fetcher node into the library folder.

### Transport: Veilid first, WebRTC when needed *(decided; browsers on WebRTC only for now)*

Browsers use only the WebRTC path until they can run Veilid (see Browser
client). Native clients use both paths, with the switching rule.

- **Veilid path.** Control (session start, index, seek, status) by `app_call`;
  segment chunks by `app_message`, striped across several of the library
  node's private routes at once, with missing-chunk repair as in `veilid-vc`.
  The browser publishes its own route only if replies need it (an `app_call`
  answer already returns along the incoming path).
- **WebRTC path.** Offer, answer and ICE candidates are exchanged by
  `app_call` over Veilid; a browser sends its calls through the bridge. Media
  travels over an ordered, reliable data channel. STUN is tried first. The
  TURN relay on the VPS is used only when a direct connection cannot be made;
  it sees both ends' addresses, but only ciphertext.
- **Switching rule.** The player measures delivered throughput continuously.
  The Veilid path counts as **reliable** for a tier when, over a 30-second
  window, delivered throughput is at least 1.25 times the tier's bitrate, no
  segment arrives later than its playback deadline, and fewer than 2% of
  chunks need repair; it drops a tier, then switches to WebRTC, when that fails
  for two consecutive windows. These thresholds were starting values; phase 0
  kept them (see Phase 0 results). The rule applies wherever both paths
  exist: native clients now, and browsers once they run Veilid over
  WebTransport.
- **Route death** is normal: the sender fails over to a spare route from the
  rendezvous pool without stopping playback; a stall longer than the buffer
  counts against the Veilid path.

### Browser client *(WebRTC now, Veilid over WebTransport later: owner, 2026-11-18)*

- The existing PWA, served from the website host. **Now** it does not run a
  Veilid node. It opens a secure WebSocket to the bridge, reads the sign-in
  and directory records through it, and sends its `app_call`s to the library
  node's private routes through it. The session handshake, and everything
  after it, is encrypted end to end between the browser and the library node.
- Sign in, read the directory and fetch the index from the library node. Set
  up WebRTC (offer, answer and candidates by `app_call`), then play with MSE
  from the data channel, choosing the tier from measured throughput and
  seeking by segment.
- Start a fetch: paste a magnet link, a `.torrent`, or an Internet Archive item
  address; the request goes to the owner's library node, which hands it to the
  fetcher node.
- A status page: library node and fetcher node online, transfers, and the Tor
  monitor (below).
- **Later, the browser runs its own Veilid node over WebTransport**,
  bootstrapping through the entry node, once all of these hold:
  1. Veilid 0.6.0 (the WebTransport release) is out.
  2. Veilid's bootstrap nodes advertise WebTransport, and a real browser on an
     HTTPS page becomes ready and allocates a private route through the entry
     node. To check this, re-run phase 0's browser test.
  3. The browser supports WebTransport with certificate hashes: Chromium does,
     Firefox mostly, Safari is unverified. Browsers without it stay on the
     bridge and WebRTC.

  From then on the browser follows approach 3 (Veilid first, WebRTC when
  needed), and the bridge is kept only as a fallback.
- **Possible sooner: Veilid in the browser through our own relay** *(not
  decided; tested 2026-11-19, see Phase 0 results)*. The browser runs its own
  Veilid node on secure WebSocket and sends everything through the entry node
  as its outbound relay. That gets past the `NeedsMoreTestedNodes` stall
  without waiting for 0.6.0. It needs:
  1. A patched veilid-wasm build, about 70 lines over three changes:
     - keep the hostname in `wss://` addresses;
     - implement the outbound-relay choice (`get_outbound_relay_peer`, a stub
       upstream);
     - let reachability pings go through the outbound relay.
  2. The browser set to `ws.connect=false` and IPv4 only.
  3. A Veilid build that includes secure WebSocket support.

  What it costs:
  - We maintain a patched build until upstream takes the change.
  - Every browser's Veilid traffic passes through the entry node, so it uses
    the VPS's CPU and transfer allowance.
  - The stock entry node forwards only over connections it already has open to
    other nodes. That is enough today, but depends on which nodes it is
    connected to. A patched entry node fixes this (tested; see Phase 0
    results), at the price of maintaining a patched veilid-server too.

  Privacy holds: routes are still built across the public network, so the
  entry node sees encrypted traffic, not where it goes. This path would
  replace the bridge for browsers that run it. Upstreaming the change, as a
  merge request to Veilid, is the way to stop maintaining it.

### Bridge (website host) *(call)*

A small service beside the entry node, used only while browsers cannot run
Veilid.

- Browsers connect to it with a secure WebSocket from the website's own
  origin. It is an ordinary HTTPS endpoint and may sit behind the web server,
  because it is not a Veilid node.
- It reaches Veilid through the entry node's local client API, rather than
  running a second node on the small host.
- It has two operations only: read a DHT value (by record key and subkey), and
  send an `app_call` to a private route and return the reply. Messages are at
  most 32 KiB and rate-limited per connection. It makes no DHT writes.
- It holds no keys and never sees plaintext: records are encrypted with the
  media key, and sessions are encrypted end to end. It does see the browser's
  address, which records and routes are used, message sizes and timing. It
  keeps counters, not logs.
- Its calls go out through a safety route, so the library node does not learn
  the host's address. Through the library's private route, the host learns
  only the route, not where the library is.

### Entry node (VPS)

- A `veilid-server` that terminates secure WebSocket and TLS itself on a
  public port (never behind a reverse proxy: see Phase 0 results), with a
  signed bootstrap record of its own. It stores no records of its own beyond
  what Veilid nodes normally hold.
- **Now** it is the bridge's Veilid access. **Later** it is the browsers'
  entry point. At Veilid 0.6.0, its browser-facing transport moves from
  secure WebSocket (deprecated upstream) to WebTransport.
- If browsers take the own-relay path (see Browser client), the entry node is
  also their outbound relay and carries all of their Veilid traffic.
- It must fit the VPS's memory; if it cannot, a different small host is used.
- The TURN relay lives on the same host. Whether browsers will relay
  Veilid-path video through the entry node is measured once they can run
  Veilid.

### Fetcher node (Chromecast), through Tor *(Tor decided by the owner)*

- Part of the RVAH TV app, running as a foreground service while fetching.
- **Tor in-process** with `arti`. All of the fetcher's torrent traffic goes
  through it; UDP features (mainline DHT, uTP, local peer discovery, UDP
  trackers) are switched off so nothing leaves outside Tor. Each torrent gets
  its own isolated circuits.
- HTTP(S) trackers, peer exchange, TCP peers, and BEP 19 web seeds over HTTPS
  (preferred when present: Internet Archive torrents carry them).
- **No speed cap** *(owner's decision)*. No seeding (Tor allows no incoming
  connections).
- Pieces are verified against the torrent's piece hashes, then sent to the
  library node over Veilid with the `veilid-vc` transfer (manifest, striped
  chunks, repair), and deleted from the Chromecast once the library node has
  acknowledged them. Storage on the Chromecast is a rolling buffer.
- **Input:** a magnet link, a `.torrent` file, or an Internet Archive item
  address. What a person fetches, and whether they may, is that person's
  responsibility *(owner's decision)*; the fetcher does not check licences.

### Tor monitor

Three levels, shown on the status page:

1. **Network baseline.** Daily pull of the Tor Project's published OnionPerf
   data from metrics.torproject.org (`onionperf-throughput.csv`,
   `onionperf-latencies.csv`, `onionperf-buildtimes.csv`,
   `bandwidth-flags.csv`): median throughput per download, round-trip
   latency, circuit build times, advertised capacity by relay type. Daily and
   about two days behind; used as a baseline, not live.
2. **Live probe** on the fetcher node every few minutes: build a fresh circuit
   and time it; download a fixed 5 MiB file from the VPS over Tor and record
   time to first byte and throughput. Plus passive numbers from the torrent
   traffic: per-circuit throughput, round-trip time, circuit failures.
3. **Own share.** For each relay in the fetcher's active circuits, its current
   rate divided by the relay's consensus bandwidth ("using 40% of this exit"),
   and its total rate against total exit capacity.

The page warns when the live probe falls well below the baseline (starting
value: median throughput under half of the Tor Project's median for three
probes running) or circuit failures rise.

### Several people

- Each person has their own identity, directory record, and nodes. The
  website, bridge, entry node and TURN relay are shared infrastructure and
  hold nothing per person.
- No sharing between people in this version.

### Security and privacy

- Media and index travel encrypted end to end (session key between the
  browser and the library node) inside Veilid's own encryption, or inside
  DTLS on WebRTC.
- The VPS holds the static files, the bridge, the entry node and the TURN
  relay. It never holds keys, indexes, or media at rest. The bridge and the
  TURN relay see addresses, message sizes and timing, never plaintext.
- The library node's HTTP or debug interfaces, if any, bind to loopback only.
- The passphrase never leaves the browser; the DHT holds only ciphertext.

## Phases

0. **Speed test.** Extend `veilid-vc` with a rate sweep (raise the offered
   rate step by step; record where delivered throughput levels off and loss
   climbs) and multi-route striping (3 to 8 routes at once), plus route
   lifetime under steady load. Run between a home machine standing in for the
   library node and a remote browser-like node through the entry node.
   Output: a short report against video bitrates that sets the tiers and
   switching thresholds. *Done 2026-11-17. The browser path could not run,
   which led to the 2026-11-18 revision: see Phase 0 results.*
1. **Library node, bridge and WebRTC playback in the browser**, for one
   person, signed in by pairing.
2. **Passphrase sign-in and the directory record.** Browsers read the records
   through the bridge; the owner tool writes the owner subkeys.
3. **Fetcher node** on the Chromecast through Tor, handing off to the library
   node over Veilid with phase 0's striped transfer.
4. **Tor monitor** and the status page.
5. **Several people**: hardening, and limits on the bridge, entry node and
   TURN relay.

Later:
- Browsers on Veilid over WebTransport, with the switching rule, once the
  conditions under Browser client hold. Or sooner, through our own relay
  (patched veilid-wasm, see Browser client), if the owner chooses it.
- The RVAH TV add-on and a native Veilid adapter (Veilid first, WebRTC when
  needed).

## Phase 0 results

Measured on 17 November 2026 with `veilid-vc` (its `docs/speed-report.md` has
the method, every table and the CSVs under `measurements/2026-11-17/`). A native
sender standing in for the library node and a native receiver standing in for the
browser, as two Veilid nodes on one machine, on the public network, so every chunk
crossed the internet through relay nodes (default routing: a one-hop safety route,
the node's default private routes). Each configuration was measured once, minutes
apart. **The browser path was not measured** (see below).

**Measured ceilings.**
- One private route delivered about 20 Mbit/s with 0.3% first-pass loss and about
  40 Mbit/s at best (1.1% loss when offered 50); offered 75 it collapsed (35%
  loss).
- Five routes striped delivered 41 Mbit/s with 0.3% loss and 55 Mbit/s with 0.4%
  loss; no loss-based ceiling was found up to 75 offered, and at 32,000-byte
  chunks a 112 Mbit/s offer lost 0.1% and delivered 57.8 (the shortfall is not
  shown to be the path).
  Stripes of 3 and 8 reached about 51 Mbit/s at 75 offered.
- That is four to five times the 10 Mbit/s that the 8 Mbit/s tier needs with its
  1.25 margin, so Veilid's speed is not what limits the tiers; the library node's
  home uplink will be. Chunk size (16,384 against 32,000 bytes) made no
  difference seen up to 50 Mbit/s offered; at 75 the larger chunk lost 2.7%
  against 0.4% (one sample each).
- A 31-minute hold at 11.3 Mbit/s over five routes delivered 10.9 Mbit/s in every
  step (at least 1.06 times the 8 Mbit/s tier's 10 Mbit/s), with 0.03% of chunks
  needing repair.
- Route death is the cost. A single route under load failed about every 3
  minutes; stripes of three to eight, every 4 to 10 minutes (the hold: every 10).
  A step with a failure ran longer than comparable steps without one by about 1
  to 3.5 seconds at stripe 1 and 0.1 to 2.4 seconds at stripe 5 (4.5 in one
  19-second step), the other routes carrying on; repair passes alone cost 2 to 2.5
  seconds each for the first, so the two cannot be separated. Outliers: a status
  call timing out five times in a row (35.7 seconds above the usual) and a
  stripe-5 session start that needed three repair passes (17.6 seconds).

**Recommended tiers and stripe count.**
- Keep the three tiers (1.5, 4 and 8 Mbit/s). All three met the throughput and
  repair clauses of the rule at stripe 5, and the 4 and 8 Mbit/s tiers at stripe
  8 and at stripe 1 (up to about 22 Mbit/s offered). The 1.5 Mbit/s tier at
  stripes 3 and 8 did not hold at its own operating point: the 1.9 Mbit/s step
  lost 2.7% and 3.2% of chunks on the first pass and delivered under the 1.875
  needed, and stripe 8 met the rule only from 2.9 Mbit/s offered upward (cause
  not known). A fourth, higher tier is not ruled out by Veilid (20
  Mbit/s went through with under 0.5% loss at stripes 1, 3 and 5) but is not
  added: the home uplink and the entry node's load are unmeasured.
- Stripe across **5 routes from a published pool of 8**. Stripe 1 carries the
  throughput but a death adds 1 to 3.5 seconds to a step (extra step time, not a
  measured stall) with no other route to carry on. Stripes 3 and 8 had longer
  loss episodes than stripe 5 (loss over 2% in eight steps up to 4.4 Mbit/s
  offered for stripe 3, five steps for stripe 8); stripe 5 had a shorter one
  (its first two steps, 19.5% and 2.8%, the first taking 79 seconds with three
  repair passes) and none after 0.6 Mbit/s. Cause unknown, and one sample each,
  so not a controlled comparison.
- The library node must keep the pool fresh. Three spares lasted 13 to 17 minutes
  at the failure rates seen, so the player re-reads the directory record when the
  spares fall to one, not when they run out.
- Control calls should not wait for five timeouts: replace the control route on
  the first timeout, or ask on two routes.

**Thresholds.** No number changed: 1.25 times the tier's bitrate, a 30-second
window, under 2% of chunks repaired, two consecutive failed windows. One caution
and one gap. The repair share is noisy in a small window: 30 seconds at 1.5
Mbit/s is about 343 chunks at the 16,384 bytes measured (about 176 at 32,000), so
2% is seven chunks (three to four at 32,000), and fresh routes lost up to 23
chunks in a session's first step; count repairs over at least 500 chunks
(merge windows at the low tiers) and do not fail a tier on a session's first
window alone. The deadline clause is not decided by this data: a sweep has no
playback clock, and its extra time per step is only a proxy for a late chunk. The
extra time was about 3.5 seconds for a failure on its own, up to about 10 with
two or three repair passes, and twice more: 17.6 seconds at a stripe-5 session
start and 35.7 in the control-timeout loop. A buffer of 10 seconds covers all but
those two; so prebuffer about 20 seconds before playback starts and keep at
least 10 after, and fix the control timeout as above.

**Browser path: could not run, and why.** A browser-like node (secure WebSocket
only) could not become ready, so run 3 did not run. A real browser was then
tried on 18 November. The findings:
- The entry node must terminate WebSocket and TLS itself. Behind a reverse proxy,
  veilid-core classes every browser as a LocalNetwork peer, so the browser never
  gets public peers (it stayed at 3 live peers). Fixed on the server: with the
  entry node terminating wss itself the same client learned 40 to 46 peers.
- It still did not become ready, even after 15 minutes. veilid-core wants about a
  quarter of its known peers to have answered it (read from the source, not
  confirmed by counting), and a wss-only node can reach only the entry node.
- **Real veilid-wasm in headless Chromium**, built from the veilid 0.5.8 source
  with secure WebSocket enabled (the stock build leaves it out). The speed test
  above used veilid-core 0.5.7. From an HTTPS page it never became ready in 10
  minutes: the browser blocked every plain `ws://` connection as mixed content,
  which left only the entry node.
  Patching past each obstacle in turn showed three walls:
  1. veilid-wasm rewrites a `wss://` address to the peer's IP, so the
     certificate check fails;
  2. confirming its own address needs at least four candidate nodes;
  3. then comes the same `NeedsMoreTestedNodes` stall as the browser-like node.

  From a plain-HTTP page (the control), it was ready in 7 to 9 seconds and
  allocated a private route in 11 to 27, three times out of three. A stalled
  HTTPS client also re-bootstraps against the entry node about 0.7 times a
  second.
- **Upstream.** veilid-wasm's own README lists running on HTTPS sites as not
  implemented. Veilid deprecated secure WebSocket (issue 487) in favour of
  WebTransport (issue 460). WebTransport was merged into the 0.6.0
  pre-release branch on 2026-11-03, under the milestone "Release 0.6.0 -
  WebTransport", and is not yet released. It connects browsers to nodes by IP,
  using rolling self-signed certificates pinned by hash, which removes the
  secure-WebSocket wall once the network runs it. The outbound relay the
  README once planned is still open (issue 430).
- **Decision (owner, 2026-11-18): WebRTC now, WebTransport later.** See
  Browser client and Phases.
- **Outbound relay test (2026-11-19).** The outbound relay turned out to be
  mostly built in veilid-core already. Only the function that chooses the
  relay is a stub, on every upstream branch including 0.6.0-pre. A throwaway
  patched veilid-wasm (about 70 lines) made the entry node the browser's
  outbound relay. It was tested in headless Chromium on an HTTPS page, with
  real certificate checks, on the public network, through the stock entry
  node:
  - Relay plus hostname fix alone: not ready. The relay was in place, but the
    browser only checked nodes it could reach directly, so 1 node answered
    against the 9 needed.
  - With the third change, so those checks go through the relay: **ready in
    about 5 seconds, private route in 10 to 15.**
  - Two browser tabs messaging over each other's private routes for 10
    minutes: 115 of 115 calls answered, median round trip about 175 ms;
    57–58 of 58 messages arrived each way.
  - Each browser held 1 to 2 connections to the entry node, with no reconnect
    storm and no certificate errors. Plain HTTP still works with the patch.
  - Both address families: not ready. IPv4 only is still required.
  - Stock nodes worked with the patched browsers unchanged. The wire format
    already supports outbound relays.
  - The stock entry node never puts clients on its relay allow list (the code
    that would is unused). So it forwards only over connections it already
    holds; nodes it has no connection to stay out of reach (about 14 of 43 in
    one run).
  - **Relay allow-list fix (tested the same day on a temporary second
    veilid-server on the VPS, since removed).** The relay allow-lists a client
    whose signed node info names it as the client's outbound relay:
    - Allow-listing alone made things worse. The stock relay then looks up
      unknown nodes inline, a DHT search of about 9 seconds (up to 17), which
      stalls the browser's connection: 7 of 18 route allocations, 30% loss.
    - With the lookup moved off that path, it is solid. Measured side by side
      with the stock relay:
      - routes 18 of 18 (stock 19 of 19), at the same speed;
      - 43 → 71 nodes answering (stock 31 → 58);
      - 222 of 235 sends to nodes the relay had no connection to were
        delivered.
    - A safe version needs an opt-in, a cap on clients and rate limits, since
      any node can name itself our client.

  This adds the own-relay path under Browser client as a possibility. It does
  not change phase 1.

The owner's open question on bandwidth now concerns the TURN relay (see Open:
for the owner).

## Decided by the owner

- Approach 3: Veilid first, WebRTC when Veilid cannot keep up.
- Browsers: WebRTC now, Veilid over WebTransport later (2026-11-18). This
  replaces "the visitor's browser runs its own Veilid node", which phase 0
  showed is not possible with stock Veilid on an HTTPS page today. A patched
  build, using our own relay, is possible: see Open.
- Sign-in with no account server.
- Users are the owner and other people, each with their own machines.
- The fetcher uses Tor for torrents, with no speed cap.
- The fetcher takes any magnet, `.torrent` or Internet Archive item; licensing
  is each person's responsibility.
- Live Tor monitoring while the app runs.

## Open: for the owner

- **Browsers on Veilid through our own relay:** take the patched path (see
  Browser client) before 0.6.0, and offer the change upstream, or wait for
  WebTransport. Either way, phase 1 is unchanged.
- **Who may use the shared website, bridge, entry node, and TURN relay:**
  anyone, or only people the owner invites (an invite token the bridge, entry
  node and TURN relay accept, without being an account).
- **Bandwidth:** whether the VPS's TURN relay may carry video for everyone
  when a direct WebRTC connection fails (and later, Veilid-path video for
  browsers that relay through the entry node), or whether a separate relay
  host with its own transfer allowance is planned from the start.

## Calls made in this design (open to change)

- A separate media identity; media nodes and browsers never get the RVAH
  profile or its provider credentials.
- Owner keypair on full devices only, restorable by passphrase or recovery
  file; nodes write only their own directory subkeys (`SMPL`).
- Per-device authorization lists on the library node; shared-computer
  sign-ins are session-only and expire.
- Sign-in code is the full record key, used by QR code or paste.

- Video stays out of the DHT; the DHT holds directory records only.
- Browser first; the TV later.
- Passphrase sign-in uses a sign-in code (the record key) plus passphrase.
- Library node in Rust, Linux first; `ffmpeg`/`ffprobe` for preparation;
  fMP4 segments; three quality tiers.
- Media encrypted with `rvah-stream-relay` frames end to end.
- Fetcher inside the RVAH TV app as a foreground service.
- No per-person sharing in this version.
- Reliability thresholds and the monitor's warning level as starting values,
  to be set from phase 0.
- The bridge reaches Veilid through the entry node's client API. It only
  reads DHT values and sends `app_call`s: no writes, no keys.
- Until browsers run Veilid, the owner subkeys are written by an owner tool on
  the owner's laptop, and browser full devices send signed authorizations and
  revocations to the library node through the bridge.
- Phases reordered: WebRTC playback in the browser comes first. The Veilid
  path for playback arrives with the TV add-on and with browsers on
  WebTransport.
- The browser's WebRTC path starts from `shadow-peer`'s data channel and MSE
  playback.

## Left to the builder

- Which Rust BitTorrent engine (it must route all TCP through a SOCKS or
  custom connector to arti, turn off every UDP feature, and support BEP 19, or
  have web seeds added).
- Segment length, chunk size, number of routes, buffer sizes.
- The DHT record schemas and their versioning.
- How the library node is packaged and kept running (systemd user service or
  similar).
- Exact KDF parameters, within what browsers handle in a few seconds.
