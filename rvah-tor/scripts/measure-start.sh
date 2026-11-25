#!/usr/bin/env bash
# Measures how long rvah-tor-cli takes to go from a bare info hash to a stream
# that is ready (10 s of video buffered), and prints a table.
#
# Usage: scripts/measure-start.sh [-n RUNS] [-t TIMEOUT_S] [-b CLI] [-l LOGDIR] [-p POOL] [-w PLAY_S] [-B BUFFER_S] [-f FROM_S] [-c WANT] [-a] FILM=HASH[:RUNTIME_S]...
#
#   FILM=HASH  a title for the table and the 40-hex-digit info hash. Hashes are
#              only ever read from the command line; they are never printed,
#              stored or written to a log. A bare HASH is labelled "film N".
#   :RUNTIME_S the film's running time in seconds, after the hash. It is passed
#              to the CLI as --runtime-s, which sets the bitrate the engine
#              assumes (file size / runtime), and with it how many bytes "10 s
#              of video" is. Without it the engine assumes 8 Mbit/s, which for a
#              film of lower bitrate asks for far more than 10 s of video.
#   -n RUNS    runs per film (default 3). The first run of each film starts
#              with a fresh Tor state directory (cold); the rest reuse it (warm).
#   -t SECONDS the CLI's --timeout-s (default 180).
#   -b CLI     the binary to run (default: release build of rvah-tor-cli in
#              $CARGO_TARGET_DIR, or target/). With -a it is pushed to the device.
#   -l LOGDIR  keep each run's raw output (status lines, which carry file names)
#              and the result rows (results.jsonl).
#   -p POOL    set the tunnel pool (4, 8, 16, ...); default follows the device.
#   -w PLAY_S  after ready, pace a real reader for this many seconds (default 0).
#   -B SECONDS read like a player that keeps this many seconds of video in a
#              buffer of its own: as fast as it can until the buffer is full,
#              then at playback speed (default 0: read at exactly the bitrate).
#              A runtime shorter than the film's real one plays it faster,
#              which stands in for a higher bitrate.
#   -f SECONDS start playback this many seconds into the film (default 0).
#   -c WANT    give every run a folder cache of its own, deleted afterwards,
#              that asks for `nothing` beyond what is played (hand-off only),
#              for the rest of the playing `file`, or for `everything`. The
#              table then says how much was handed to it, how much of that
#              was fetched for it alone, and how many pieces it missed.
#   -a         run on an Android device over adb instead of on this computer.
#              The device is the one named by $ANDROID_SERIAL, which must be set;
#              every adb call passes it with -s. Before each run the device must
#              be awake and not playing media, or the remaining runs are skipped.
#              Everything is deleted from the device when the script ends.
#
# Prints one row per run, then medians and the share of runs ready within 60 s.
set -u

runs=3
timeout_s=180
cli=""
logdir=""
use_adb=0
pool=""
play_s=0
player_buffer=0
play_from=0
cache_want=""
while getopts "n:t:b:l:p:w:B:f:c:ah" opt; do
    case $opt in
        n) runs=$OPTARG ;;
        t) timeout_s=$OPTARG ;;
        b) cli=$OPTARG ;;
        l) logdir=$OPTARG ;;
        p) pool=$OPTARG ;;
        w) play_s=$OPTARG ;;
        B) player_buffer=$OPTARG ;;
        f) play_from=$OPTARG ;;
        c) cache_want=$OPTARG ;;
        a) use_adb=1 ;;
        *) sed -n '2,39p' "$0" | sed 's/^# \{0,1\}//'; exit 1 ;;
    esac
done
shift $((OPTIND - 1))
[[ $play_s =~ ^[0-9]+$ ]] || { echo "-w needs nonnegative whole seconds" >&2; exit 1; }
if [[ -n $pool ]] && { [[ ! $pool =~ ^[0-9]+$ ]] || ((pool < 4 || pool > 2147483648 || (pool & (pool - 1)) != 0)); }; then
    echo "-p needs a power of two at least 4" >&2; exit 1
fi
[[ $player_buffer =~ ^[0-9]+$ ]] || { echo "-B needs nonnegative whole seconds" >&2; exit 1; }
[[ $play_from =~ ^[0-9]+$ ]] || { echo "-f needs nonnegative whole seconds" >&2; exit 1; }
[[ -z $cache_want || $cache_want =~ ^(nothing|file|everything)$ ]] || { echo "-c needs nothing, file or everything" >&2; exit 1; }
extra_args="--play-s $play_s"
((play_from > 0)) && extra_args="$extra_args --play-from-s $play_from"
[[ -n $pool ]] && extra_args="$extra_args --pool $pool"
((player_buffer > 0)) && extra_args="$extra_args --player-buffer-s $player_buffer"
# Playback can include a startup period and a bounded stall allowance.
[[ $runs =~ ^[1-9][0-9]*$ && $timeout_s =~ ^[1-9][0-9]*$ ]] || { echo "-n and -t need positive numbers" >&2; exit 1; }
hard_timeout=$((timeout_s + play_s + 90))
[[ $# -gt 0 ]] || { echo "no films given (FILM=HASH ...)" >&2; exit 1; }
command -v jq >/dev/null || { echo "jq is needed" >&2; exit 1; }

titles=()
hashes=()
runtimes=()
for arg in "$@"; do
    if [[ $arg == *=* ]]; then
        title=${arg%%=*}
        rest=${arg#*=}
    else
        title="film $((${#titles[@]} + 1))"
        rest=$arg
    fi
    hash=${rest%%:*}
    runtime=""
    [[ $rest == *:* ]] && runtime=${rest#*:}
    [[ $hash =~ ^[0-9a-fA-F]{40}$ ]] || { echo "an argument has no valid 40-digit hex info hash" >&2; exit 1; }
    [[ -z $runtime || $runtime =~ ^[1-9][0-9]*$ ]] || { echo "a runtime must be a positive number of seconds" >&2; exit 1; }
    titles+=("$title")
    hashes+=("$hash")
    runtimes+=("$runtime")
done

work=$(mktemp -d) || exit 1
dev_dir=/data/local/tmp/rvah-tor-cli
dev_touched=0
results=$work/results.jsonl
: >"$results"
[[ -n $logdir ]] && mkdir -p "$logdir"

adb_shell() { adb -s "$ANDROID_SERIAL" shell "$@"; }

cleanup() {
    rm -rf "$work"
    # Only a device that was written to is cleaned; a sleeping one is not touched.
    if ((use_adb && dev_touched)); then
        adb_shell "rm -rf $dev_dir" >/dev/null 2>&1
        if adb_shell "[ -e $dev_dir ] && echo present" 2>/dev/null | grep -q present; then
            echo "WARNING: $dev_dir is still on the device" >&2
        else
            echo "device folder removed" >&2
        fi
    fi
}
trap cleanup EXIT

if ((use_adb)); then
    [[ -n ${ANDROID_SERIAL:-} ]] || { echo "ANDROID_SERIAL must be set for -a" >&2; exit 1; }
    [[ -f $cli ]] || { echo "-a needs -b with the device binary" >&2; exit 1; }
else
    cli=${cli:-${CARGO_TARGET_DIR:-target}/release/rvah-tor-cli}
    [[ -x $cli ]] || { echo "no binary at the given path (build with: cargo build --release -p rvah-tor-cli)" >&2; exit 1; }
fi

# The device must be awake (never woken by us) and not playing anything.
device_free() {
    local wake
    wake=$(adb_shell 'dumpsys power | grep mWakefulness=' | tr -d '\r ')
    if [[ $wake != mWakefulness=Awake ]]; then
        echo "device is not awake (${wake:-unknown}): not touching it" >&2
        return 1
    fi
    if adb_shell 'dumpsys media_session' | grep -q 'PlaybackState {state=3'; then
        echo "a video is playing on the device: not touching it" >&2
        return 1
    fi
}

# run_one STATE_NAME HASH RUNTIME_S -> the CLI's output on stdout
run_one() {
    local state=$1 hash=$2 runtime=$3 runtime_args="" kept
    [[ -n $runtime ]] && runtime_args="--runtime-s $runtime"
    # A fresh folder cache for every run, or the second would find the
    # first one's pieces in it.
    if ((use_adb)); then kept=$dev_dir/kept; else kept=$work/kept; fi
    [[ -n $cache_want ]] && runtime_args="$runtime_args --cache-dir $kept --cache-want $cache_want"
    if ((use_adb)); then
        adb_shell "umask 077; cd $dev_dir && rm -rf cache kept && timeout -s KILL $hard_timeout ./rvah-tor-cli start --state $dev_dir/$state --cache $dev_dir/cache --info-hash $hash --timeout-s $timeout_s $runtime_args $extra_args" | tr -d '\r'
    else
        rm -rf "$work/cache" "$work/kept"
        # shellcheck disable=SC2086
        timeout -s KILL $hard_timeout "$cli" start --state "$work/$state" --cache "$work/cache" --info-hash "$hash" --timeout-s "$timeout_s" $runtime_args $extra_args
    fi
}

if ((use_adb)); then
    device_free || { echo "skipped: every run"; exit 0; }
    dev_touched=1
    adb_shell "umask 077; mkdir -p $dev_dir" || exit 1
    adb -s "$ANDROID_SERIAL" push "$cli" "$dev_dir/rvah-tor-cli" >/dev/null || exit 1
    adb_shell "chmod 700 $dev_dir/rvah-tor-cli"
fi

skipped=0
for i in "${!titles[@]}"; do
    title=${titles[$i]}
    state=state-$i
    for ((run = 1; run <= runs; run++)); do
        if ((run == 1)); then
            temp=cold
            if ((use_adb)); then adb_shell "rm -rf $dev_dir/$state"; else rm -rf "${work:?}/$state"; fi
        else
            temp=warm
        fi
        if ((use_adb)) && ! device_free; then
            skipped=1
            jq -nc --arg film "$title" --argjson run "$run" --arg temp "$temp" --arg runtime "${runtimes[$i]}" \
                '{film:$film, run:$run, temp:$temp, runtime_s:($runtime | tonumber? // null), result:"skipped"}' >>"$results"
            continue
        fi
        out=$(run_one "$state" "${hashes[$i]}" "${runtimes[$i]}")
        [[ -n $logdir ]] && printf '%s\n' "$out" >"$logdir/$(printf '%s' "$title" | tr -c 'A-Za-z0-9' _)-$run.jsonl"
        last=$(printf '%s\n' "$out" | tail -n 1)
        if ! jq -e '.result' >/dev/null 2>&1 <<<"$last"; then
            last='{"result":"crashed"}'
        fi
        jq -c --arg film "$title" --argjson run "$run" --arg temp "$temp" --arg runtime "${runtimes[$i]}" \
            '{film:$film, run:$run, temp:$temp, runtime_s:($runtime | tonumber? // null)} + .' <<<"$last" >>"$results"
    done
done

jq -s -r '
  def f: if . == null then "-" else tostring end;
  def mb: if . == null then "-" else ((. / 1024 | floor) | tostring) end;
  def mib: if . == null then "-" else ((. / 104857.6 | round) / 10 | tostring) end;
  "| film | runtime s | run | tor | result | t_tor_ready_s | t_first_peer_s | t_metadata_s | t_ready_s | swaps | peak RSS MB | read MiB | stalls | stall s | lost race MiB | cancelled MiB | repeated | timed out | cpu s | to cache MiB | fetched for it MiB | missed |",
  "|---|---|---|---|---|---|---|---|---|---|---|---|---|---|---|---|---|---|---|---|---|---|",
  (.[] | "| \(.film) | \(.runtime_s | f) | \(.run) | \(.temp) | \(.result) | \(.t_tor_ready_s | f) | \(.t_first_peer_s | f) | \(.t_metadata_s | f) | \(.t_ready_s | f) | \(.swaps | f) | \(.peak_rss_kb | mb) | \(.playback.bytes | mib) | \(.playback.stalls | f) | \(.playback.stall_s | f) | \(.waste.lost_race | mib) | \(.waste.cancelled | mib) | \(.waste.repeated_blocks | f) | \(.waste.timed_out_blocks | f) | \(.cpu_s | f) | \(.cache.handed_off_bytes | mib) | \(.cache.fill_bytes | mib) | \(.cache.missed_pieces | f) |")
' "$results"

[[ -n $logdir ]] && cp "$results" "$logdir/results.jsonl"

echo
jq -s -r '
  def median: map(select(. != null)) | sort | if length == 0 then "-"
      elif length % 2 == 1 then .[length / 2 | floor]
      else ((.[length / 2 - 1] + .[length / 2]) / 2) end | tostring;
  def share(rs): (rs | map(select(.t_ready_s != null and .t_ready_s < 60)) | length) as $n
      | "\($n)/\(rs | length)";
  ([.[] | select(.result != "skipped")]) as $done
  | "runs: \($done | length) (skipped: \(length - ($done | length)))",
    "medians: tor ready \($done | map(.t_tor_ready_s) | median) s, first peer \($done | map(.t_first_peer_s) | median) s, metadata \($done | map(.t_metadata_s) | median) s, ready \($done | map(.t_ready_s) | median) s (over runs that reached each step)",
    "playback stalled over 5 s: \($done | map(select((.playback.stall_s // 0) > 5)) | length)/\($done | length)",
    "ready within 60 s: \(share($done)); ready at all: \($done | map(select(.t_ready_s != null)) | length)/\($done | length)"
' "$results"
exit 0
