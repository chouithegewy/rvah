# Personal media over Veilid: design

Status: design, not yet planned. Builds on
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
- Many Tor clients or proxies run to multiply propagation or appear as many
  peers (to Tor or to Veilid).
- An "account" that the server operator can read or reset.
- Video that only starts after the whole file has moved.

## What exists to build on

- `web/`: a static PWA with an in-browser Veilid node
  (`@bmv437/veilid-wasm` 0.5.6, WebSocket only, `wss://` bootstrap required
  on HTTPS), encrypted profiles in IndexedDB with WebCrypto key wrapping,
  ten-minute ECDH device pairing, DHT profile publishing, and a mock Veilid
  network for tests.
- `rvah-profile`, `rvah-sync`: the encrypted profile format and its DHT
  layout (signed head, 24 KiB chunks, 512 KiB cap).
- `rvah-stream-relay`: AES-256-GCM frames of up to 48 KiB, segment digests,
  HMAC delivery receipts, RAM-only retention.
- `veilid-vc` (separate public repo, `chouithegewy/veilid-vc`): Veilid latency
  probe and a reliable file transfer over private routes (manifest by
  `app_call`, chunks by `app_message`, missing-chunk repair, a pool of routes
  published through a DHT rendezvous record).
- `shadow-peer` (separate repo): verified piece cache (WASM verifier, OPFS),
  MSE playback, WebRTC data-channel swarm with coordinator signalling.

## Constraints

- **Veilid messages.** `app_message` and `app_call` carry at most 32,768 bytes
  and cross the sender's safety route and the receiver's private route.
  Throughput through private routes was measured in phase 0 (see Phase 0
  results): far above the video tiers, so re-encoding and the WebRTC path are
  decided by the home uplink and by route failures, not by Veilid's speed.
- **Browser nodes.** A browser node only connects out over WebSocket and cannot
  accept connections. It needs a `wss://` entry node, and traffic to it is
  relayed. If the entry node is its relay, Veilid-path video crosses that node.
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
   The browser always runs its own Veilid node for sign-in, the directory, and
   the Veilid path.

## Design

### Parts

| Part | Runs on | Role |
|---|---|---|
| Library node | the owner's laptop on the home LAN | stores and indexes media, prepares it for browsers, serves it |
| Fetcher node | a Chromecast with Google TV (RVAH TV app) | fetches torrents through Tor and hands them to the library node |
| Browser client | any browser at the website's address | signs in, finds the owner's nodes, plays |
| Entry node | the website host | `wss://` Veilid entry point for browser nodes |
| Website | the website host (static files only) | serves the PWA |

Every node is a Veilid node. Library and fetcher nodes have no public listener.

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
for it over a private route.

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
  start, so the entry node or a TURN server only ever carries ciphertext.
- **Receiving fetched media** from the fetcher node into the library folder.

### Transport: Veilid first, WebRTC when needed *(decided)*

- **Veilid path.** Control (session start, index, seek, status) by `app_call`;
  segment chunks by `app_message`, striped across several of the library
  node's private routes at once, with missing-chunk repair as in `veilid-vc`.
  The browser publishes its own route only if replies need it (an `app_call`
  answer already returns along the incoming path).
- **WebRTC path.** Offer and answer exchanged by `app_call` over Veilid; media
  over an ordered, reliable data channel; STUN first. A TURN relay on the VPS
  is optional, used only when a direct connection cannot be made.
- **Switching rule.** The player measures delivered throughput continuously.
  The Veilid path counts as **reliable** for a tier when, over a 30-second
  window, delivered throughput is at least 1.25 times the tier's bitrate, no
  segment arrives later than its playback deadline, and fewer than 2% of
  chunks need repair; it drops a tier, then switches to WebRTC, when that fails
  for two consecutive windows. These thresholds were starting values; phase 0
  kept them (see Phase 0 results).
- **Route death** is normal: the sender fails over to a spare route from the
  rendezvous pool without stopping playback; a stall longer than the buffer
  counts against the Veilid path.

### Browser client

- The existing PWA, served from the website host. On load it starts its own
  Veilid node, bootstrapping through the entry node.
- Sign in, read the directory, fetch the index from the library node, play
  with MSE, choose the tier from measured throughput, seek by segment.
- Start a fetch: paste a magnet link, a `.torrent`, or an Internet Archive item
  address; the request goes to the owner's library node, which hands it to the
  fetcher node.
- A status page: library node and fetcher node online, transfers, and the Tor
  monitor (below).

### Entry node (VPS)

- A `veilid-server` configured to accept WebSocket connections and to terminate
  TLS itself on a public port (not behind a reverse proxy: see Phase 0 results), so
  HTTPS pages can reach it. It stores no records of its own beyond what Veilid
  nodes normally hold.
- It must fit the VPS's memory; if it cannot, a different small host is used.
- Whether it ends up as browser nodes' relay (carrying Veilid-path video) is
  measured in phase 0; the TURN relay, if any, also lives here.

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

- Each person has their own identity, directory record, and nodes. The website
  and entry node are shared infrastructure and hold nothing per person.
- No sharing between people in this version.

### Security and privacy

- Media and index travel encrypted end to end (session key between the
  browser and the library node) inside Veilid's own encryption, or inside
  DTLS on WebRTC.
- The VPS holds static files, the entry node, and optionally TURN; it never
  holds keys, indexes, or media at rest.
- The library node's HTTP or debug interfaces, if any, bind to loopback only.
- The passphrase never leaves the browser; the DHT holds only ciphertext.

## Phases

0. **Speed test.** Extend `veilid-vc` with a rate sweep (raise the offered
   rate step by step; record where delivered throughput levels off and loss
   climbs) and multi-route striping (3 to 8 routes at once), plus route
   lifetime under steady load. Run between a home machine standing in for the
   library node and a remote browser-like node through the entry node.
   Output: a short report against video bitrates that sets the tiers and
   switching thresholds. *Done 2026-11-17, except the browser path: see Phase 0
   results.*
1. **Library node and Veilid-path playback**, one person, signed in by pairing.
2. **Passphrase sign-in and the directory record.**
3. **WebRTC path** and the switching rule.
4. **Fetcher node** on the Chromecast through Tor, handing off to the library
   node.
5. **Tor monitor** and the status page.
6. **Several people**: hardening, entry-node limits.
Later: RVAH TV add-on and a native Veilid adapter.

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
  chunks a 112 Mbit/s offer lost 0.1% (the harness's step size ran out first).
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
  Mbit/s went through with under 0.5% loss) but is not added: the home uplink and
  the entry node's load are unmeasured.
- Stripe across **5 routes from a published pool of 8**. Stripe 1 carries the
  throughput but a death interrupts delivery (1 to 3.5 seconds) with no other
  route to carry on. Stripes 3 and 8 had longer loss episodes than stripe 5 (loss
  over 2% in eight steps up to 4.4 Mbit/s offered for stripe 3, five steps for
  stripe 8); stripe 5 had a shorter one (its first two steps, 19.5% and 2.8%, the
  first taking 79 seconds with three repair passes) and none after 0.6 Mbit/s.
  Cause unknown, and one sample each, so not a controlled comparison.
- The library node must keep the pool fresh. Three spares lasted 13 to 17 minutes
  at the failure rates seen, so the player re-reads the directory record when the
  spares fall to one, not when they run out.
- Control calls should not wait for five timeouts: replace the control route on
  the first timeout, or ask on two routes.

**Thresholds.** No number changed: 1.25 times the tier's bitrate, a 30-second
window, under 2% of chunks repaired, two consecutive failed windows. One caution
and one gap. The repair share is noisy in a small window: 30 seconds at 1.5
Mbit/s is about 170 chunks, so 2% is three chunks, and fresh routes lost up to 23
chunks in a session's first step; count repairs over at least 500 chunks
(merge windows at the low tiers) and do not fail a tier on a session's first
window alone. The deadline clause is not decided by this data: a sweep has no
playback clock, and its extra time per step is only a proxy for a late chunk. The
extra time was about 3.5 seconds for a failure on its own, up to about 10 with
two or three repair passes, and twice more: 17.6 seconds at a stripe-5 session
start and 35.7 in the control-timeout loop. A buffer of 10 seconds covers all but
those two; so prebuffer about 20 seconds before playback starts and keep at
least 10 after, and fix the control timeout as above.

**Browser path: not measured, and a blocker found.** Whether browser-bound video
crosses the entry node, and what that costs it, is still open (the design continues
to assume it does). A browser-like node (secure WebSocket only) could not become
ready, so run 3 did not run. Two findings:
- The entry node must terminate WebSocket and TLS itself. Behind a reverse proxy,
  veilid-core classes every browser as a LocalNetwork peer, so the browser never
  gets public peers (it stayed at 3 live peers). Fixed on the server: with the
  entry node terminating wss itself the same client learned 40 to 46 peers.
- It still did not become ready, even after 15 minutes. veilid-core wants about a
  quarter of its known peers to have answered it (read from the source, not
  confirmed by counting), and a wss-only node can reach only the entry node. So a
  browser node on an HTTPS page, through one wss entry node, may never be ready.
  Open: more wss-terminating nodes, a different arrangement, or a veilid-core
  change. This needs settling before phase 1 relies on the browser path.
The owner's open question on bandwidth for the entry node stays open.

## Decided by the owner

- Approach 3: Veilid first, WebRTC when Veilid cannot keep up.
- The visitor's browser runs its own Veilid node.
- Sign-in with no account server.
- Users are the owner and other people, each with their own machines.
- The fetcher uses Tor for torrents, with no speed cap.
- The fetcher takes any magnet, `.torrent` or Internet Archive item; licensing
  is each person's responsibility.
- Live Tor monitoring while the app runs.

## Open: for the owner

- **Who may use the shared website, entry node, and TURN relay:** anyone, or
  only people the owner invites (an invite token the entry node and TURN
  accept, without being an account).
- **Bandwidth:** whether the VPS may carry Veilid-path video for everyone
  (browser nodes very likely relay through the entry node), or a separate
  relay host with its own transfer allowance is planned from the start.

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

## Left to the builder

- Which Rust BitTorrent engine (it must route all TCP through a SOCKS or
  custom connector to arti, turn off every UDP feature, and support BEP 19, or
  have web seeds added).
- Segment length, chunk size, number of routes, buffer sizes.
- The DHT record schemas and their versioning.
- How the library node is packaged and kept running (systemd user service or
  similar).
- Exact KDF parameters, within what browsers handle in a few seconds.
