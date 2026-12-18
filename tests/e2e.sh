#!/usr/bin/env bash
set -euo pipefail

REPO_ROOT="$(cd "$(dirname "$0")/.." && pwd)"
BIN="$REPO_ROOT/build/clever-hot-reload"
PROC_LIB="$REPO_ROOT/native/target/release/libhr_proc.a"
WORKER_LIB="$REPO_ROOT/native/target/release/libhr_worker.a"

echo "=== Building no_std Rust bridges (ThinLTO) & clever-hot-reload CLI (release) ==="
cargo test --workspace --manifest-path "$REPO_ROOT/native/Cargo.toml" --quiet
cargo build --release --workspace --manifest-path "$REPO_ROOT/native/Cargo.toml" --quiet
mkdir -p "$REPO_ROOT/build"
clever c "$REPO_ROOT/src/main.clvr" --exe --split-units --release --caps=host --link "$PROC_LIB" -o "$BIN"

TMPDIR_E2E="$(mktemp -d "${TMPDIR:-/tmp}/clever-hot-reload-e2e.XXXXXX")"
PIDS_TO_CLEAN=()

cleanup() {
  for p in "${PIDS_TO_CLEAN[@]:-}"; do
    if [[ -n "$p" ]] && kill -0 "$p" 2>/dev/null; then
      kill -TERM "$p" 2>/dev/null || true
    fi
  done
  sleep 0.5
  for p in "${PIDS_TO_CLEAN[@]:-}"; do
    if [[ -n "$p" ]] && kill -0 "$p" 2>/dev/null; then
      kill -KILL "$p" 2>/dev/null || true
    fi
  done
  rm -rf "$TMPDIR_E2E"
}
trap cleanup EXIT

fail() {
  echo "FAIL: $*" >&2
  exit 1
}

wait_for_exact_line() {
  local file="$1"
  local line="$2"
  local timeout_s="${3:-25}"
  local deadline=$(( $(date +%s) + timeout_s ))
  while (( $(date +%s) <= deadline )); do
    if grep -qxF "$line" "$file" 2>/dev/null; then
      return 0
    fi
    sleep 0.05
  done
  echo "Timed out waiting for exact line '$line' in $file. Contents:" >&2
  cat "$file" >&2 || true
  return 1
}

wait_for_pattern() {
  local file="$1"
  local pattern="$2"
  local timeout_s="${3:-25}"
  local deadline=$(( $(date +%s) + timeout_s ))
  while (( $(date +%s) <= deadline )); do
    if grep -qF "$pattern" "$file" 2>/dev/null; then
      return 0
    fi
    sleep 0.05
  done
  echo "Timed out waiting for pattern '$pattern' in $file. Contents:" >&2
  cat "$file" >&2 || true
  return 1
}

echo "=== Test 1: Direct mode, empty/space args (M1), bare -o name (M2), CLI validation ==="
OUT1="$("$BIN" --no-hot-reload "$REPO_ROOT/examples/hello_cli" -o "$TMPDIR_E2E/direct1" -- a "" "two words" 2>"$TMPDIR_E2E/direct1.err")"
echo "$OUT1" | grep -qxF "hello_cli v1 arg=a arg= arg=two words" || fail "empty/space arg mismatch: [$OUT1]"

# M2: bare `-o app` without slash must not search PATH
mkdir -p "$TMPDIR_E2E/bare_out"
OUT2="$(cd "$TMPDIR_E2E/bare_out" && "$BIN" --hot-reload=false -o bare_app "$REPO_ROOT/examples/hello_cli" -- ok 2>"$TMPDIR_E2E/direct2.err")"
echo "$OUT2" | grep -qxF "hello_cli v1 arg=ok" || fail "bare -o output mismatch: [$OUT2]"
[[ -x "$TMPDIR_E2E/bare_out/bare_app" ]] || fail "bare_app binary missing"

# CLI validation errors must return exit code 2
set +e
"$BIN" --debounce not_a_num "$REPO_ROOT/examples/hello_cli" 2>/dev/null; C1=$?
"$BIN" -w 2>/dev/null; C2=$?
"$BIN" --worker --no-hot-reload "$REPO_ROOT/examples/hello_cli" 2>/dev/null; C3=$?
set -e
[[ "$C1" -eq 2 && "$C2" -eq 2 && "$C3" -eq 2 ]] || fail "CLI validation exit codes expected 2/2/2, got $C1/$C2/$C3"
echo "PASS: Test 1 (direct mode, M1 empty args, M2 bare -o, CLI validation)"

echo "=== Test 2: Interactive TTY program in direct mode (H2, no SIGTTIN hang) ==="
if command -v script >/dev/null 2>&1; then
  mkdir -p "$TMPDIR_E2E/tty_app/src"
  cat > "$TMPDIR_E2E/tty_app/clever.toml" <<'EOF'
[package]
name = "tty_app"
EOF
  cat > "$TMPDIR_E2E/tty_app/src/main.clvr" <<'EOF'
package tty_app

fun main(io: Io): U8 {
  val (out0, err0, inp0, _, _, _, _, _) = io
  var out = out0
  var err = err0
  var inp = inp0
  err.println(b"TTY_PROMPT")
  val b = inp.readByte()
  if (b == 88u64) {
    err.println(b"TTY_GOT_X")
    out.println(b"TTY_GOT_X")
    return 0u8
  }
  err.println(b"TTY_UNEXPECTED")
  1u8
}
EOF
  TTY_LOG="$TMPDIR_E2E/tty.log"
  printf 'X\n' | timeout 15 script -qec "\"$BIN\" --no-hot-reload -o \"$TMPDIR_E2E/tty_bin\" \"$TMPDIR_E2E/tty_app\"" /dev/null >"$TTY_LOG" 2>&1 || {
    cat "$TTY_LOG" >&2
    fail "TTY direct mode hung or failed"
  }
  grep -qF "TTY_GOT_X" "$TTY_LOG" || { cat "$TTY_LOG" >&2; fail "TTY child did not receive input"; }
  echo "PASS: Test 2 (interactive PTY direct mode)"
else
  echo "SKIP: Test 2 (script command not installed)"
fi

echo "=== Test 3: Air mode under hidden/build ancestor (H1) + relative target (M3) + external dep + error recovery ==="
HIDDEN_BASE="$TMPDIR_E2E/.hidden_worktree/build"
mkdir -p "$HIDDEN_BASE/dep_lib/src" "$HIDDEN_BASE/air_app/src"
cat > "$HIDDEN_BASE/dep_lib/clever.toml" <<'EOF'
[package]
name = "dep_lib"
EOF
cat > "$HIDDEN_BASE/dep_lib/src/lib.clvr" <<'EOF'
package dep_lib

fun depTag(): String = "dep1"
EOF

cat > "$HIDDEN_BASE/air_app/clever.toml" <<'EOF'
[package]
name = "air_app"

[deps]
dep_lib = { path = "../dep_lib" }
EOF
cat > "$HIDDEN_BASE/air_app/src/main.clvr" <<'EOF'
package air_app

import dep_lib.depTag

fun appVersion(): String = "v1"

partial fun main(io: Io): U8 {
  val (_, err0, _, _, _, _, net0, _) = io
  var err = err0
  var net = net0
  val line = "AIR_BANNER ${appVersion()} ${depTag()}"
  err.println(line.utf8)
  val _ = net.trapSignals()
  val p = net.poller()
  var ev = Bytes.zeros(64u64)
  while (net.stopped() == 0u64) {
    val _w = net.wait(p, ev, 200u64)
  }
  val _c = net.close(p)
  0u8
}
EOF

AIR_LOG="$TMPDIR_E2E/air.log"
# Invoke with RELATIVE target `src/main.clvr` from inside hidden ancestor dir (tests both H1 and M3!)
(cd "$HIDDEN_BASE/air_app" && exec "$BIN" --debounce 80 --poll 30 src/main.clvr) >"$AIR_LOG" 2>&1 &
AIR_PID=$!
PIDS_TO_CLEAN+=("$AIR_PID")

wait_for_exact_line "$AIR_LOG" "AIR_BANNER v1 dep1" 25 || fail "air initial boot"
grep -qF "dep_lib" "$AIR_LOG" || fail "air mode with relative src/main.clvr did not discover ../dep_lib"
AIR_CHILD_PID1="$(grep 'running pid=' "$AIR_LOG" | sed -E 's/.*pid=([0-9]+).*/\1/' | tail -n 1)"

# 3a: Edit main app under hidden ancestor -> triggers reload and kills old child PID
sed -i 's/"v1"/"v2"/' "$HIDDEN_BASE/air_app/src/main.clvr"
wait_for_exact_line "$AIR_LOG" "AIR_BANNER v2 dep1" 25 || fail "air reload v1->v2 under hidden ancestor"
! kill -0 "$AIR_CHILD_PID1" 2>/dev/null || fail "old air child pid $AIR_CHILD_PID1 still alive"

# 3b: Edit external relative-path dependency ../dep_lib -> triggers reload
sed -i 's/"dep1"/"dep2"/' "$HIDDEN_BASE/dep_lib/src/lib.clvr"
wait_for_exact_line "$AIR_LOG" "AIR_BANNER v2 dep2" 25 || fail "air reload on external dep edit"

# 3c: Inject compile error -> watcher must stay alive and report error
printf '\nfun broken(: U64 = ???\n' >> "$HIDDEN_BASE/air_app/src/main.clvr"
wait_for_pattern "$AIR_LOG" "keeping watcher alive" 25 || fail "air compile error not reported"
kill -0 "$AIR_PID" 2>/dev/null || fail "air watcher exited on compile error"

# 3d: Fix compile error -> auto-recovers to v3
cat > "$HIDDEN_BASE/air_app/src/main.clvr" <<'EOF'
package air_app

import dep_lib.depTag

fun appVersion(): String = "v3"

partial fun main(io: Io): U8 {
  val (_, err0, _, _, _, _, net0, _) = io
  var err = err0
  var net = net0
  val line = "AIR_BANNER ${appVersion()} ${depTag()}"
  err.println(line.utf8)
  val _ = net.trapSignals()
  val p = net.poller()
  var ev = Bytes.zeros(64u64)
  while (net.stopped() == 0u64) {
    val _w = net.wait(p, ev, 200u64)
  }
  val _c = net.close(p)
  0u8
}
EOF
wait_for_exact_line "$AIR_LOG" "AIR_BANNER v3 dep2" 25 || fail "air recovery to v3"

kill -TERM "$AIR_PID"
wait "$AIR_PID" || fail "air mode non-zero exit on SIGTERM"
echo "PASS: Test 3 (air mode under hidden ancestor + relative target + external dep + error recovery)"

echo "=== Test 4: Stateful Worker (state preservation, H3 stderr flood, M5 multiline, M4 reset-state, trap, timeout) ==="
mkdir -p "$TMPDIR_E2E/worker_app/src"
cat > "$TMPDIR_E2E/worker_app/clever.toml" <<EOF
[package]
name = "worker_app"

[deps]
hot_reload = { path = "$REPO_ROOT" }
EOF
# Extend the stateful_worker example with `noisy` (>128 KiB stderr) and `hang` (timeout test)
cat > "$TMPDIR_E2E/worker_app/src/main.clvr" <<'EOF'
package worker_app

import std.strings.*
import hot_reload.protocol.*
import hot_reload.worker.HrWorkerStdio
import hot_reload.worker.*

fun workerTag(): String = "v1"
const STEP: U64 = 1u64

data CounterState(val count: U64, val label: String)

impl WorkerHandler for CounterState {
  fun onHello(&mut this, payload: &Bytes, out: &mut Buf<U8>): ResponseOp {
    out.append(encodeHelloPayload(PROTOCOL_VERSION))
    ResponseOp.Ok
  }

  fun onCall(&mut this, payload: &Bytes, out: &mut Buf<U8>): ResponseOp {
    val cmd = fromUtf8Lossy(payload)
    if (cmd == "inc") {
      this = this.copy(count = this.count +% STEP)
      val msg = "${workerTag()}:count=${this.count}"
      out.append(msg.utf8)
      return ResponseOp.Ok
    }
    if (cmd == "get") {
      val msg = "${workerTag()}:count=${this.count}:label=${this.label}"
      out.append(msg.utf8)
      return ResponseOp.Ok
    }
    if (cmd.startsWith("label ")) {
      val nextLabel = cmd.slice(6u64, cmd.len) ?: ""
      this = this.copy(label = nextLabel)
      val msg = "${workerTag()}:label=${this.label}"
      out.append(msg.utf8)
      return ResponseOp.Ok
    }
    if (cmd == "multiline") {
      val msg = "${workerTag()}:line1\nline2"
      out.append(msg.utf8)
      return ResponseOp.Ok
    }
    if (cmd == "trap") {
      val z = payload.len - 4u64
      val boom = 42u64 / z
      out.pushLe64(boom)
      return ResponseOp.Ok
    }
    if (cmd == "hang") {
      var x = 1u64
      for (k in 0u64 until 2_500_000_000u64) {
        x = (x *% 6364136223846793005u64 +% 1442695040888963407u64) ^ (k >> 3u64)
      }
      out.pushLe64(x)
      return ResponseOp.Ok
    }
    val errMsg = "unknown command: $cmd"
    out.append(errMsg.utf8)
    ResponseOp.Err
  }

  fun onSaveState(&mut this, out: &mut Buf<U8>): ResponseOp {
    out.pushLe64(this.count)
    val lb = this.label.utf8
    out.pushLe32(lb.len.truncU32())
    out.append(lb)
    ResponseOp.Ok
  }

  fun onLoadState(&mut this, state: &Bytes, out: &mut Buf<U8>): ResponseOp {
    if (state.len < 12u64) {
      out.append(b"invalid state: too short")
      return ResponseOp.Err
    }
    val count = state.loadLe64(0u64)
    val labelLen = state.loadLe32(8u64).toU64()
    if (12u64 + labelLen != state.len) {
      out.append(b"invalid state: length mismatch")
      return ResponseOp.Err
    }
    val labelBytes = state.sub(12u64, labelLen).toBuf()
    val label = String.fromUtf8(labelBytes) ?: "init"
    this = CounterState(count, label)
    ResponseOp.Ok
  }
}

partial fun main(io: Io, stdio: &mut HrWorkerStdio): U8 {
  val (_, err0, _, _, _, _, _, _) = io
  var err = err0
  // Emit >128 KiB of stderr on startup to test H3 (live stderr forwarding & zero 64 KiB pipe deadlock)
  var chunk = Bytes.withCapacity(1024u64)
  for (k in 0u64 until 1020u64) { chunk.push(87u8) }
  chunk.push(10u8)
  for (r in 0u64 until 130u64) {
    err.write(chunk)
  }
  err.println(b"WORKER_BOOT_STDERR_MARKER")

  var state = CounterState(0u64, "init")
  val exit = runWorkerStdio(state, stdio)
  when (exit) {
    WorkerExit.Shutdown -> 0u8
    WorkerExit.Eof -> 0u8
    else -> 1u8
  }
}
EOF

FIFO_IN="$TMPDIR_E2E/worker.in"
mkfifo "$FIFO_IN"
W_OUT="$TMPDIR_E2E/worker.out"
W_ERR="$TMPDIR_E2E/worker.err"

exec 3<>"$FIFO_IN"
"$BIN" --worker --debounce 80 --poll 30 --timeout 1500 --link "$WORKER_LIB" "$TMPDIR_E2E/worker_app" <"$FIFO_IN" >"$W_OUT" 2>"$W_ERR" &
W_PID=$!
PIDS_TO_CLEAN+=("$W_PID")

wait_for_exact_line "$W_OUT" "READY gen=1" 25 || { cat "$W_ERR" >&2; fail "worker initial READY (H3 >128 KiB stderr)"; }
grep -qF "WORKER_BOOT_STDERR_MARKER" "$W_ERR" || fail "H3 worker stderr was not forwarded to host stderr"

# 4a: Mutate state and check M5 single-line escaping
echo "status" >&3
wait_for_pattern "$W_OUT" "STATUS gen=1 state=running" 10 || fail "worker status gen=1"
PID_GEN1="$(grep 'STATUS gen=1' "$W_OUT" | sed -E 's/.*pid=([0-9]+).*/\1/' | tail -n 1)"

echo "call inc" >&3
wait_for_exact_line "$W_OUT" "OK v1:count=1" 10 || fail "worker inc #1"
echo "call inc" >&3
wait_for_exact_line "$W_OUT" "OK v1:count=2" 10 || fail "worker inc #2"
echo "call label persisted-state" >&3
wait_for_exact_line "$W_OUT" "OK v1:label=persisted-state" 10 || fail "worker set label"
echo "call multiline" >&3
wait_for_exact_line "$W_OUT" 'OK v1:line1\nline2' 10 || fail "M5 multiline payload not escaped to single line"

# 4b: Hot-reload Worker source (v1 -> v2, STEP 1 -> 10) and verify state preservation
sed -i 's/fun workerTag(): String = "v1"/fun workerTag(): String = "v2"/' "$TMPDIR_E2E/worker_app/src/main.clvr"
sed -i 's/const STEP: U64 = 1u64/const STEP: U64 = 10u64/' "$TMPDIR_E2E/worker_app/src/main.clvr"
wait_for_pattern "$W_OUT" "RELOADED gen=2" 25 || { cat "$W_ERR" >&2; fail "worker reload gen=2"; }

echo "status" >&3
wait_for_pattern "$W_OUT" "STATUS gen=2 state=running" 10 || fail "worker status gen=2"
PID_GEN2="$(grep 'STATUS gen=2' "$W_OUT" | sed -E 's/.*pid=([0-9]+).*/\1/' | tail -n 1)"
[[ "$PID_GEN1" != "$PID_GEN2" ]] || fail "worker PID did not change across reload"
! kill -0 "$PID_GEN1" 2>/dev/null || fail "old worker pid $PID_GEN1 is still alive!"

echo "call get" >&3
wait_for_exact_line "$W_OUT" "OK v2:count=2:label=persisted-state" 10 || fail "state not preserved after reload"
echo "call inc" >&3
wait_for_exact_line "$W_OUT" "OK v2:count=12" 10 || fail "new STEP=10 logic did not apply on preserved state"

# 4c: Inject compile error -> host stays alive, BUILD_ERR is single-line escaped, old v2 worker still serves calls
cp "$TMPDIR_E2E/worker_app/src/main.clvr" "$TMPDIR_E2E/worker_app/src/main.clvr.good"
printf '\nfun broken_syntax( -> ???\n' >> "$TMPDIR_E2E/worker_app/src/main.clvr"
wait_for_pattern "$W_OUT" "BUILD_ERR " 25 || { cat "$W_ERR" >&2; fail "worker compile error not reported"; }
kill -0 "$W_PID" 2>/dev/null || fail "worker host crashed on compile error"

echo "call get" >&3
wait_for_exact_line "$W_OUT" "OK v2:count=12:label=persisted-state" 10 || fail "old worker should stay usable after compile error"

# 4d: Fix compile error (v3) -> reloads cleanly with state preserved
cp "$TMPDIR_E2E/worker_app/src/main.clvr.good" "$TMPDIR_E2E/worker_app/src/main.clvr"
sed -i 's/fun workerTag(): String = "v2"/fun workerTag(): String = "v3"/' "$TMPDIR_E2E/worker_app/src/main.clvr"
wait_for_pattern "$W_OUT" "RELOADED gen=3" 25 || { cat "$W_ERR" >&2; fail "worker recovery gen=3"; }
echo "call get" >&3
wait_for_exact_line "$W_OUT" "OK v3:count=12:label=persisted-state" 10 || fail "state lost after compile error recovery"

# 4e: Trigger runtime trap -> host survives and tail captures clv_install_trap_report() even after >128 KiB boot logs!
echo "call trap" >&3
wait_for_pattern "$W_OUT" "CRASH " 10 || { cat "$W_ERR" >&2; fail "runtime trap did not emit CRASH"; }
grep -qF "trap: a run-time check failed" "$W_OUT" || {
  cat "$W_OUT" >&2
  fail "missing clv_install_trap_report() message in CRASH tail"
}
kill -0 "$W_PID" 2>/dev/null || fail "host process died when worker trapped!"

# 4f: Edit source (v4) after trap -> recovers last saved state with stale-restore notice
sed -i 's/fun workerTag(): String = "v3"/fun workerTag(): String = "v4"/' "$TMPDIR_E2E/worker_app/src/main.clvr"
wait_for_pattern "$W_OUT" "RELOADED gen=4" 25 || { cat "$W_ERR" >&2; fail "worker recovery after trap gen=4"; }
echo "call get" >&3
wait_for_exact_line "$W_OUT" "OK v4:count=12:label=persisted-state" 10 || fail "worker did not recover last saved state after trap"

# 4g: Trigger Worker timeout -> host emits TIMEOUT, kills hung worker, survives
echo "call hang" >&3
wait_for_pattern "$W_OUT" "TIMEOUT" 10 || { cat "$W_ERR" >&2; fail "hanging worker did not trigger TIMEOUT"; }
kill -0 "$W_PID" 2>/dev/null || fail "host died on worker timeout"

# 4h: reset-state + reload -> starts fresh with count=0, label=init
echo "reset-state" >&3
wait_for_exact_line "$W_OUT" "STATE_RESET" 10 || fail "reset-state failed"
echo "reload" >&3
wait_for_pattern "$W_OUT" "RELOADED gen=5 state_bytes=0" 25 || { cat "$W_ERR" >&2; fail "reload after reset-state failed"; }
echo "call get" >&3
wait_for_exact_line "$W_OUT" "OK v4:count=0:label=init" 10 || fail "worker state was not reset"

echo "quit" >&3
wait_for_exact_line "$W_OUT" "BYE" 10 || fail "worker quit ack"
exec 3>&-
wait "$W_PID" || fail "worker host non-zero exit on quit"
echo "PASS: Test 4 (stateful worker + H3 stderr flood + M5 escaping + trap tail + timeout + reset-state)"

echo "=== Test 5: CLI --option=value parsing and timing upper-bound rejection ==="
OUT_EQ="$("$BIN" --hot-reload=false --out="$TMPDIR_E2E/eq_out" --debounce=80 --poll=30 --timeout=1500 --grace=500 "$REPO_ROOT/examples/hello_cli" -- eq_ok 2>"$TMPDIR_E2E/eq.err")"
echo "$OUT_EQ" | grep -qxF "hello_cli v1 arg=eq_ok" || fail "--option=value direct output mismatch: [$OUT_EQ]"
[[ -x "$TMPDIR_E2E/eq_out" ]] || fail "--out= binary missing"

assert_cli_exit2() {
  local desc="$1"
  shift
  set +e
  "$BIN" "$@" 2>/dev/null
  local rc=$?
  set -e
  [[ "$rc" -eq 2 ]] || fail "CLI validation ($desc) expected exit 2, got $rc"
}

assert_cli_exit2 "timeout u64 near-max" --timeout 18446744073709551614 "$REPO_ROOT/examples/hello_cli"
assert_cli_exit2 "timeout above max" --timeout=86400001 "$REPO_ROOT/examples/hello_cli"
assert_cli_exit2 "debounce above max" --debounce=3600001 "$REPO_ROOT/examples/hello_cli"
assert_cli_exit2 "poll above max" --poll=3600001 "$REPO_ROOT/examples/hello_cli"
assert_cli_exit2 "grace above max" --grace=3600001 "$REPO_ROOT/examples/hello_cli"
assert_cli_exit2 "unexpected boolean =value" --worker=true "$REPO_ROOT/examples/hello_cli"
assert_cli_exit2 "empty --out=" --out= "$REPO_ROOT/examples/hello_cli"
echo "PASS: Test 5 (CLI --option=value parsing and timing upper-bound rejection)"

echo "=== Test 6: Nested [deps] deduplication & symlinked source file watching in air mode ==="
SYM_EXT="$TMPDIR_E2E/sym_ext"
SYM_APP="$TMPDIR_E2E/sym_air_app"
mkdir -p "$SYM_EXT" "$SYM_APP/nested_dep/src" "$SYM_APP/src" "$SYM_APP/extras"

cat > "$SYM_EXT/trigger.clvr" <<'EOF'
// external symlinked source file v1
EOF

cat > "$SYM_APP/nested_dep/clever.toml" <<'EOF'
[package]
name = "nested_dep"
EOF
cat > "$SYM_APP/nested_dep/src/lib.clvr" <<'EOF'
package nested_dep

fun nestedTag(): String = "nested1"
EOF

cat > "$SYM_APP/clever.toml" <<'EOF'
[package]
name = "sym_air_app"

[deps]
nested_dep = { path = "./nested_dep" }
EOF

# Symlinked .clvr inside the watched root pointing to a file outside the watched root
# (placed under extras/ so `clever c` does not reject symlinks under src/ or root-level .clvr)
ln -s "$SYM_EXT/trigger.clvr" "$SYM_APP/extras/linked_trigger.clvr"

cat > "$SYM_APP/src/main.clvr" <<'EOF'
package sym_air_app

import nested_dep.nestedTag

partial fun main(io: Io): U8 {
  val (_, err0, _, _, _, _, net0, _) = io
  var err = err0
  var net = net0
  val line = "SYM_BANNER ${nestedTag()}"
  err.println(line.utf8)
  val _ = net.trapSignals()
  val p = net.poller()
  var ev = Bytes.zeros(64u64)
  while (net.stopped() == 0u64) {
    val _w = net.wait(p, ev, 200u64)
  }
  val _c = net.close(p)
  0u8
}
EOF

SYM_AIR_LOG="$TMPDIR_E2E/sym_air.log"
"$BIN" --debounce=80 --poll=30 --out="$TMPDIR_E2E/sym_air_bin" "$SYM_APP" >"$SYM_AIR_LOG" 2>&1 &
SYM_AIR_PID=$!
PIDS_TO_CLEAN+=("$SYM_AIR_PID")

wait_for_exact_line "$SYM_AIR_LOG" "SYM_BANNER nested1" 25 || { cat "$SYM_AIR_LOG" >&2; fail "sym_air initial boot"; }

# Verify nested_dep is pruned and only 1 watched root is logged
grep -qxF "[hot-reload] watching 1 root(s):" "$SYM_AIR_LOG" || {
  cat "$SYM_AIR_LOG" >&2
  fail "expected exactly 1 deduplicated watch root for nested [deps]"
}
ROOT_LINES="$(grep -cF "[hot-reload]   - " "$SYM_AIR_LOG" || true)"
[[ "$ROOT_LINES" -eq 1 ]] || { cat "$SYM_AIR_LOG" >&2; fail "expected 1 watched root line, got $ROOT_LINES"; }
if grep -F "[hot-reload]   - " "$SYM_AIR_LOG" | grep -qF "nested_dep"; then
  cat "$SYM_AIR_LOG" >&2
  fail "nested_dep appeared as a duplicate watched root"
fi

# Verify editing nested_dep still reloads via parent root (gen #2)
sed -i 's/"nested1"/"nested2_updated"/' "$SYM_APP/nested_dep/src/lib.clvr"
wait_for_exact_line "$SYM_AIR_LOG" "SYM_BANNER nested2_updated" 25 || { cat "$SYM_AIR_LOG" >&2; fail "nested_dep edit did not trigger reload"; }
wait_for_pattern "$SYM_AIR_LOG" "reloaded gen #2" 10 || { cat "$SYM_AIR_LOG" >&2; fail "missing reloaded gen #2 log"; }
SYM_CHILD_PID2="$(grep 'reloaded gen #2' "$SYM_AIR_LOG" | sed -E 's/.*pid=([0-9]+).*/\1/' | tail -n 1)"

# Verify editing external symlink target triggers hot reload (gen #3)
printf '// external symlinked source file v2 updated\n' > "$SYM_EXT/trigger.clvr"
wait_for_pattern "$SYM_AIR_LOG" "linked_trigger.clvr" 25 || { cat "$SYM_AIR_LOG" >&2; fail "symlinked .clvr target edit was not detected"; }
wait_for_pattern "$SYM_AIR_LOG" "reloaded gen #3" 25 || { cat "$SYM_AIR_LOG" >&2; fail "symlinked .clvr target edit did not trigger reload gen #3"; }
! kill -0 "$SYM_CHILD_PID2" 2>/dev/null || fail "old sym_air child pid $SYM_CHILD_PID2 still alive after symlink reload"

kill -TERM "$SYM_AIR_PID"
wait "$SYM_AIR_PID" || fail "sym_air mode non-zero exit on SIGTERM"
echo "PASS: Test 6 (nested [deps] deduplication & symlinked source file watching)"

echo "=== Test 7: Worker mode stdin EOF without trailing newline ==="
mkdir -p "$TMPDIR_E2E/worker_eof_app/src"
cat > "$TMPDIR_E2E/worker_eof_app/clever.toml" <<EOF
[package]
name = "stateful_worker"

[deps]
hot_reload = { path = "$REPO_ROOT" }
EOF
cp "$REPO_ROOT/examples/stateful_worker/src/main.clvr" "$TMPDIR_E2E/worker_eof_app/src/main.clvr"

W_EOF_OUT="$TMPDIR_E2E/worker_eof.out"
W_EOF_ERR="$TMPDIR_E2E/worker_eof.err"
"$BIN" --worker --debounce=80 --poll=30 --timeout=1500 --link="$WORKER_LIB" \
  --out="$TMPDIR_E2E/worker_eof_bin" "$TMPDIR_E2E/worker_eof_app" \
  < <(printf 'call inc\ncall get') >"$W_EOF_OUT" 2>"$W_EOF_ERR" &
W_EOF_PID=$!
PIDS_TO_CLEAN+=("$W_EOF_PID")

wait_for_exact_line "$W_EOF_OUT" "READY gen=1" 25 || { cat "$W_EOF_ERR" >&2; fail "worker EOF test READY"; }
wait_for_exact_line "$W_EOF_OUT" "OK v1:count=1" 10 || { cat "$W_EOF_OUT" >&2; cat "$W_EOF_ERR" >&2; fail "worker EOF test call inc"; }
wait_for_exact_line "$W_EOF_OUT" "OK v1:count=1:label=init" 10 || { cat "$W_EOF_OUT" >&2; cat "$W_EOF_ERR" >&2; fail "worker EOF test unterminated trailing call get"; }

kill -TERM "$W_EOF_PID"
wait "$W_EOF_PID" || fail "worker EOF test non-zero exit on SIGTERM"
echo "PASS: Test 7 (worker stdin EOF without trailing newline)"

echo "=== Test 8: Worker lastBuildError does not mask subsequent runtime crash ==="
mkdir -p "$TMPDIR_E2E/worker_crash_app/src"
cat > "$TMPDIR_E2E/worker_crash_app/clever.toml" <<EOF
[package]
name = "stateful_worker"

[deps]
hot_reload = { path = "$REPO_ROOT" }
EOF
cp "$REPO_ROOT/examples/stateful_worker/src/main.clvr" "$TMPDIR_E2E/worker_crash_app/src/main.clvr"

FIFO_CRASH_IN="$TMPDIR_E2E/worker_crash.in"
mkfifo "$FIFO_CRASH_IN"
W_CRASH_OUT="$TMPDIR_E2E/worker_crash.out"
W_CRASH_ERR="$TMPDIR_E2E/worker_crash.err"

exec 4<>"$FIFO_CRASH_IN"
"$BIN" --worker --debounce=80 --poll=30 --timeout=1500 --link="$WORKER_LIB" \
  --out="$TMPDIR_E2E/worker_crash_bin" "$TMPDIR_E2E/worker_crash_app" \
  <"$FIFO_CRASH_IN" >"$W_CRASH_OUT" 2>"$W_CRASH_ERR" &
W_CRASH_PID=$!
PIDS_TO_CLEAN+=("$W_CRASH_PID")

wait_for_exact_line "$W_CRASH_OUT" "READY gen=1" 25 || { cat "$W_CRASH_ERR" >&2; fail "worker crash test READY"; }
echo "call inc" >&4
wait_for_exact_line "$W_CRASH_OUT" "OK v1:count=1" 10 || fail "worker crash test initial inc"

# Inject compile error while old worker stays alive
cp "$TMPDIR_E2E/worker_crash_app/src/main.clvr" "$TMPDIR_E2E/worker_crash_app/src/main.clvr.good"
printf '\nfun broken_syntax( -> ???\n' >> "$TMPDIR_E2E/worker_crash_app/src/main.clvr"
wait_for_pattern "$W_CRASH_OUT" "BUILD_ERR " 25 || { cat "$W_CRASH_ERR" >&2; fail "worker crash test BUILD_ERR"; }
kill -0 "$W_CRASH_PID" 2>/dev/null || fail "worker host died on compile error"

# Trigger runtime crash on the surviving old worker
echo "call trap" >&4
wait_for_pattern "$W_CRASH_OUT" "CRASH " 10 || { cat "$W_CRASH_OUT" >&2; cat "$W_CRASH_ERR" >&2; fail "surviving old worker did not emit CRASH"; }

# Subsequent call must report worker crashed, NOT stale last build failed
echo "call get" >&4
wait_for_pattern "$W_CRASH_OUT" "NOT_RUNNING " 10 || { cat "$W_CRASH_OUT" >&2; cat "$W_CRASH_ERR" >&2; fail "expected NOT_RUNNING after crash"; }
NOT_RUNNING_LINE="$(grep '^NOT_RUNNING ' "$W_CRASH_OUT" | tail -n 1)"
[[ "$NOT_RUNNING_LINE" == "NOT_RUNNING "* ]] || fail "missing NOT_RUNNING line"
echo "$NOT_RUNNING_LINE" | grep -qF "worker crashed" || {
  cat "$W_CRASH_OUT" >&2
  fail "expected NOT_RUNNING to mention 'worker crashed', got: [$NOT_RUNNING_LINE]"
}
if echo "$NOT_RUNNING_LINE" | grep -qF "last build failed"; then
  cat "$W_CRASH_OUT" >&2
  fail "stale lastBuildError masked worker crash: [$NOT_RUNNING_LINE]"
fi

# Fix compile error and verify clean recovery with preserved saved state
cp "$TMPDIR_E2E/worker_crash_app/src/main.clvr.good" "$TMPDIR_E2E/worker_crash_app/src/main.clvr"
sed -i 's/fun workerTag(): String = "v1"/fun workerTag(): String = "v2"/' "$TMPDIR_E2E/worker_crash_app/src/main.clvr"
wait_for_pattern "$W_CRASH_OUT" "RELOADED gen=2" 25 || { cat "$W_CRASH_ERR" >&2; fail "worker crash test recovery gen=2"; }
echo "call get" >&4
wait_for_exact_line "$W_CRASH_OUT" "OK v2:count=1:label=init" 10 || { cat "$W_CRASH_OUT" >&2; fail "worker crash test state not recovered after fix"; }

echo "quit" >&4
wait_for_exact_line "$W_CRASH_OUT" "BYE" 10 || fail "worker crash test quit ack"
exec 4>&-
wait "$W_CRASH_PID" || fail "worker crash test non-zero exit on quit"
echo "PASS: Test 8 (worker lastBuildError does not mask subsequent runtime crash)"

echo "=== Test 9: Worker pipelined explicit reload ordering, clean EOF reload, and interrupt cancellation ==="
mkdir -p "$TMPDIR_E2E/worker_pipe_app/src"
cat > "$TMPDIR_E2E/worker_pipe_app/clever.toml" <<EOF
[package]
name = "stateful_worker"

[deps]
hot_reload = { path = "$REPO_ROOT" }
EOF
cp "$REPO_ROOT/examples/stateful_worker/src/main.clvr" "$TMPDIR_E2E/worker_pipe_app/src/main.clvr"

# 9a: Pipelined `call inc\nreload\ncall get\nquit\n` must preserve exact request/response ordering
W_PIPE_OUT="$TMPDIR_E2E/worker_pipe.out"
W_PIPE_ERR="$TMPDIR_E2E/worker_pipe.err"
timeout 30 "$BIN" --worker --debounce=80 --poll=30 --timeout=1500 --link="$WORKER_LIB" \
  --out="$TMPDIR_E2E/worker_pipe_bin" "$TMPDIR_E2E/worker_pipe_app" \
  < <(printf 'call inc\nreload\ncall get\nquit\n') >"$W_PIPE_OUT" 2>"$W_PIPE_ERR" || {
  cat "$W_PIPE_OUT" >&2
  cat "$W_PIPE_ERR" >&2
  fail "pipelined reload test exited non-zero"
}

EXPECTED_PIPE_OUT="$(printf 'READY gen=1\nOK v1:count=1\nRELOADED gen=2 state_bytes=16\nOK v1:count=1:label=init\nBYE\n')"
ACTUAL_PIPE_OUT="$(cat "$W_PIPE_OUT")"
if [[ "$ACTUAL_PIPE_OUT" != "$EXPECTED_PIPE_OUT" ]]; then
  echo "Expected exact pipelined output:" >&2
  printf '%s\n' "$EXPECTED_PIPE_OUT" >&2
  echo "Actual pipelined output:" >&2
  printf '%s\n' "$ACTUAL_PIPE_OUT" >&2
  cat "$W_PIPE_ERR" >&2
  fail "pipelined reload output ordering mismatch"
fi

# 9b: Clean stdin EOF after pipelined `call inc\nreload` (no `quit`, no trailing newline)
#     must finish the explicit reload and emit RELOADED before shutdown
W_PIPE_EOF_OUT="$TMPDIR_E2E/worker_pipe_eof.out"
W_PIPE_EOF_ERR="$TMPDIR_E2E/worker_pipe_eof.err"
"$BIN" --worker --debounce=80 --poll=30 --timeout=1500 --link="$WORKER_LIB" \
  --out="$TMPDIR_E2E/worker_pipe_eof_bin" "$TMPDIR_E2E/worker_pipe_app" \
  < <(printf 'call inc\nreload') >"$W_PIPE_EOF_OUT" 2>"$W_PIPE_EOF_ERR" &
W_PIPE_EOF_PID=$!
PIDS_TO_CLEAN+=("$W_PIPE_EOF_PID")

wait_for_exact_line "$W_PIPE_EOF_OUT" "READY gen=1" 25 || { cat "$W_PIPE_EOF_ERR" >&2; fail "pipelined EOF reload READY"; }
wait_for_exact_line "$W_PIPE_EOF_OUT" "OK v1:count=1" 10 || { cat "$W_PIPE_EOF_OUT" >&2; fail "pipelined EOF reload call inc"; }
wait_for_exact_line "$W_PIPE_EOF_OUT" "RELOADED gen=2 state_bytes=16" 25 || { cat "$W_PIPE_EOF_OUT" >&2; cat "$W_PIPE_EOF_ERR" >&2; fail "pipelined EOF reload did not finish RELOADED"; }
kill -TERM "$W_PIPE_EOF_PID"
wait "$W_PIPE_EOF_PID" || fail "pipelined EOF reload non-zero exit on SIGTERM"

# 9c: SIGTERM during an active explicit `reload` must cancel the build and emit `RELOAD_ERR cancelled`
SLOW_MARKER="$TMPDIR_E2E/slow_build_started"
BUILD_COUNT_FILE="$TMPDIR_E2E/slow_build_count"
SLOW_BUILD_SCRIPT="$TMPDIR_E2E/slow_build.sh"
cat > "$SLOW_BUILD_SCRIPT" <<EOF
#!/usr/bin/env bash
set -euo pipefail
if [[ ! -f "$BUILD_COUNT_FILE" ]]; then
  echo 1 > "$BUILD_COUNT_FILE"
  exec clever c "$TMPDIR_E2E/worker_pipe_app/src/main.clvr" --exe --split-units --caps=host --link "$WORKER_LIB" -o "$TMPDIR_E2E/worker_cancel_bin"
fi
touch "$SLOW_MARKER"
exec sleep 30
EOF
chmod +x "$SLOW_BUILD_SCRIPT"

FIFO_CANCEL_IN="$TMPDIR_E2E/worker_cancel.in"
mkfifo "$FIFO_CANCEL_IN"
W_CANCEL_OUT="$TMPDIR_E2E/worker_cancel.out"
W_CANCEL_ERR="$TMPDIR_E2E/worker_cancel.err"
exec 5<>"$FIFO_CANCEL_IN"
"$BIN" --worker --debounce=80 --poll=30 --timeout=1500 --build-cmd="$SLOW_BUILD_SCRIPT" \
  --out="$TMPDIR_E2E/worker_cancel_bin" "$TMPDIR_E2E/worker_pipe_app" \
  <"$FIFO_CANCEL_IN" >"$W_CANCEL_OUT" 2>"$W_CANCEL_ERR" &
W_CANCEL_PID=$!
PIDS_TO_CLEAN+=("$W_CANCEL_PID")

wait_for_exact_line "$W_CANCEL_OUT" "READY gen=1" 25 || { cat "$W_CANCEL_ERR" >&2; fail "cancel reload READY"; }
echo "reload" >&5
CANCEL_DEADLINE=$(( $(date +%s) + 10 ))
while [[ ! -f "$SLOW_MARKER" ]] && (( $(date +%s) <= CANCEL_DEADLINE )); do
  sleep 0.05
done
[[ -f "$SLOW_MARKER" ]] || { cat "$W_CANCEL_OUT" >&2; cat "$W_CANCEL_ERR" >&2; fail "second slow build did not start"; }
kill -TERM "$W_CANCEL_PID"
wait "$W_CANCEL_PID" || fail "cancel reload non-zero exit on SIGTERM"
exec 5>&-
grep -qxF "RELOAD_ERR cancelled" "$W_CANCEL_OUT" || {
  cat "$W_CANCEL_OUT" >&2
  cat "$W_CANCEL_ERR" >&2
  fail "expected RELOAD_ERR cancelled on SIGTERM during explicit reload"
}
echo "PASS: Test 9 (worker pipelined explicit reload ordering, clean EOF reload, and interrupt cancellation)"

echo "=== Test 10: Worker libhr_worker.a auto-discovery (no --link), HR_WORKER_LIB override/validation, and clever.toml fallback ==="
mkdir -p "$TMPDIR_E2E/worker_autolink_app/src"
cat > "$TMPDIR_E2E/worker_autolink_app/clever.toml" <<EOF
[package]
name = "stateful_worker"

[deps]
hot_reload = { path = "$REPO_ROOT" }
EOF
cp "$REPO_ROOT/examples/stateful_worker/src/main.clvr" "$TMPDIR_E2E/worker_autolink_app/src/main.clvr"

# 10a: Auto-linked `--worker` WITHOUT manual `--link` (discovered relative to executable)
W_AUTO_OUT="$TMPDIR_E2E/worker_autolink.out"
W_AUTO_ERR="$TMPDIR_E2E/worker_autolink.err"
env -u HR_WORKER_LIB timeout 30 "$BIN" --worker --debounce=80 --poll=30 --timeout=1500 \
  --out="$TMPDIR_E2E/worker_autolink_bin" "$TMPDIR_E2E/worker_autolink_app" \
  < <(printf 'call inc\ncall get\nquit\n') >"$W_AUTO_OUT" 2>"$W_AUTO_ERR" || {
  cat "$W_AUTO_OUT" >&2
  cat "$W_AUTO_ERR" >&2
  fail "auto-linked worker exited non-zero"
}
EXPECTED_AUTO_OUT="$(printf 'READY gen=1\nOK v1:count=1\nOK v1:count=1:label=init\nBYE\n')"
ACTUAL_AUTO_OUT="$(cat "$W_AUTO_OUT")"
if [[ "$ACTUAL_AUTO_OUT" != "$EXPECTED_AUTO_OUT" ]]; then
  echo "Expected auto-link output:" >&2
  printf '%s\n' "$EXPECTED_AUTO_OUT" >&2
  echo "Actual auto-link output:" >&2
  printf '%s\n' "$ACTUAL_AUTO_OUT" >&2
  cat "$W_AUTO_ERR" >&2
  fail "auto-linked worker output mismatch"
fi

# 10b: Broken HR_WORKER_LIB must fail cleanly with exit code 2 (not silently ignored)
W_BADENV_ERR="$TMPDIR_E2E/worker_badenv.err"
set +e
HR_WORKER_LIB="$TMPDIR_E2E/missing_libhr_worker.a" "$BIN" --worker \
  --out="$TMPDIR_E2E/worker_badenv_bin" "$TMPDIR_E2E/worker_autolink_app" \
  </dev/null >/dev/null 2>"$W_BADENV_ERR"
BADENV_RC=$?
set -e
[[ "$BADENV_RC" -eq 2 ]] || { cat "$W_BADENV_ERR" >&2; fail "broken HR_WORKER_LIB expected exit 2, got $BADENV_RC"; }
grep -qF "HR_WORKER_LIB" "$W_BADENV_ERR" || { cat "$W_BADENV_ERR" >&2; fail "broken HR_WORKER_LIB error message missing HR_WORKER_LIB"; }

# 10c: Valid HR_WORKER_LIB override works
cp "$WORKER_LIB" "$TMPDIR_E2E/override_worker.a"
W_ENV_OUT="$TMPDIR_E2E/worker_env.out"
W_ENV_ERR="$TMPDIR_E2E/worker_env.err"
HR_WORKER_LIB="$TMPDIR_E2E/override_worker.a" timeout 30 "$BIN" --worker --debounce=80 --poll=30 --timeout=1500 \
  --out="$TMPDIR_E2E/worker_env_bin" "$TMPDIR_E2E/worker_autolink_app" \
  < <(printf 'call inc\nquit\n') >"$W_ENV_OUT" 2>"$W_ENV_ERR" || {
  cat "$W_ENV_OUT" >&2
  cat "$W_ENV_ERR" >&2
  fail "HR_WORKER_LIB override worker failed"
}
grep -qxF "OK v1:count=1" "$W_ENV_OUT" || { cat "$W_ENV_OUT" >&2; fail "HR_WORKER_LIB override call inc failed"; }

# 10d: Isolated binary outside repo falls back to project clever.toml `[deps]` hot_reload path
mkdir -p "$TMPDIR_E2E/isolated_bin"
cp "$BIN" "$TMPDIR_E2E/isolated_bin/clever-hot-reload"
W_DEP_OUT="$TMPDIR_E2E/worker_dep.out"
W_DEP_ERR="$TMPDIR_E2E/worker_dep.err"
env -u HR_WORKER_LIB timeout 30 "$TMPDIR_E2E/isolated_bin/clever-hot-reload" --worker --debounce=80 --poll=30 --timeout=1500 \
  --out="$TMPDIR_E2E/worker_dep_bin" "$TMPDIR_E2E/worker_autolink_app" \
  < <(printf 'call inc\nquit\n') >"$W_DEP_OUT" 2>"$W_DEP_ERR" || {
  cat "$W_DEP_OUT" >&2
  cat "$W_DEP_ERR" >&2
  fail "clever.toml [deps] fallback auto-link failed"
}
grep -qxF "OK v1:count=1" "$W_DEP_OUT" || { cat "$W_DEP_OUT" >&2; fail "clever.toml [deps] fallback call inc failed"; }
echo "PASS: Test 10 (worker libhr_worker.a auto-discovery, HR_WORKER_LIB override/validation, and clever.toml fallback)"

echo "=== Test 11: HELLO maxPayload negotiation (small cap ERR without CRASH + >16 MiB round-trip) ==="
mkdir -p "$TMPDIR_E2E/worker_payload_app/src"
cat > "$TMPDIR_E2E/worker_payload_app/clever.toml" <<EOF
[package]
name = "worker_payload_app"

[deps]
hot_reload = { path = "$REPO_ROOT" }
EOF
cat > "$TMPDIR_E2E/worker_payload_app/src/main.clvr" <<'EOF'
package worker_payload_app

import std.strings.*
import hot_reload.protocol.*
import hot_reload.worker.HrWorkerStdio
import hot_reload.worker.*

data PayloadState(val count: U64, val observedHelloMax: U32, val restoredLargeBytes: U64)

impl WorkerHandler for PayloadState {
  fun onHello(&mut this, payload: &Bytes, output: &mut Buf<U8>): ResponseOp {
    val negotiated = decodeHelloMaxPayload(payload) ?: 0u32
    this = this.copy(observedHelloMax = negotiated)
    output.append(encodeHelloPayload(PROTOCOL_VERSION))
    ResponseOp.Ok
  }

  fun onCall(&mut this, payload: &Bytes, output: &mut Buf<U8>): ResponseOp {
    val command = fromUtf8Lossy(payload)
    if (command == "hello-max") {
      val message = "hello_max=${this.observedHelloMax}"
      output.append(message.utf8)
      return ResponseOp.Ok
    }
    if (command == "inc") {
      this = this.copy(count = this.count +% 1u64)
      val message = "count=${this.count}"
      output.append(message.utf8)
      return ResponseOp.Ok
    }
    if (command == "restored-bytes") {
      val message = "restored=${this.restoredLargeBytes}"
      output.append(message.utf8)
      return ResponseOp.Ok
    }
    if (command == "big256") {
      for (i in 0u64 until 256u64) { output.push(66u8) }
      return ResponseOp.Ok
    }
    output.append(b"unknown")
    ResponseOp.Err
  }

  fun onSaveState(&mut this, output: &mut Buf<U8>): ResponseOp {
    // Emit a >16 MiB state snapshot (16,800,000 bytes > default 16,777,216 cap) when negotiated higher
    if (this.observedHelloMax > MAX_FRAME_PAYLOAD) {
      var chunk = Bytes.withCapacity(4096u64)
      for (i in 0u64 until 4096u64) { chunk.push(65u8) }
      var remaining = 16_800_000u64
      while (remaining >= 4096u64) decreases (remaining) {
        output.append(chunk)
        remaining = remaining - 4096u64
      }
      for (i in 0u64 until remaining) { output.push(65u8) }
      return ResponseOp.Ok
    }
    output.pushLe64(this.count)
    ResponseOp.Ok
  }

  fun onLoadState(&mut this, state: &Bytes, output: &mut Buf<U8>): ResponseOp {
    if (state.len == 16_800_000u64) {
      this = this.copy(restoredLargeBytes = state.len)
      return ResponseOp.Ok
    }
    if (state.len != 8u64) {
      output.append(b"bad state")
      return ResponseOp.Err
    }
    this = this.copy(count = state.loadLe64(0u64))
    ResponseOp.Ok
  }
}

partial fun main(io: Io, standardIo: &mut HrWorkerStdio): U8 {
  var state = PayloadState(0u64, 0u32, 0u64)
  when (runWorkerStdio(state, standardIo)) {
    WorkerExit.Shutdown -> 0u8
    WorkerExit.Eof -> 0u8
    else -> 1u8
  }
}
EOF

# 11a: `--max-payload=128` -> oversized 256B reply cleanly emits `ERR` (not `CRASH`) and worker stays alive
W_SMALL_OUT="$TMPDIR_E2E/worker_small.out"
W_SMALL_ERR="$TMPDIR_E2E/worker_small.err"
env -u HR_WORKER_LIB timeout 30 "$BIN" --worker --max-payload=128 --debounce=80 --poll=30 --timeout=1500 \
  --out="$TMPDIR_E2E/worker_payload_bin" "$TMPDIR_E2E/worker_payload_app" \
  < <(printf 'call hello-max\ncall big256\ncall inc\nquit\n') >"$W_SMALL_OUT" 2>"$W_SMALL_ERR" || {
  cat "$W_SMALL_OUT" >&2
  cat "$W_SMALL_ERR" >&2
  fail "--max-payload=128 test exited non-zero"
}
EXPECTED_SMALL_OUT="$(printf 'READY gen=1\nOK hello_max=128\nERR response payload too large (256 > 128)\nOK count=1\nBYE\n')"
ACTUAL_SMALL_OUT="$(cat "$W_SMALL_OUT")"
if [[ "$ACTUAL_SMALL_OUT" != "$EXPECTED_SMALL_OUT" ]]; then
  echo "Expected --max-payload=128 output:" >&2
  printf '%s\n' "$EXPECTED_SMALL_OUT" >&2
  echo "Actual --max-payload=128 output:" >&2
  printf '%s\n' "$ACTUAL_SMALL_OUT" >&2
  cat "$W_SMALL_ERR" >&2
  fail "--max-payload=128 output mismatch"
fi

# 11b: `--max-payload=20971520` (20 MiB > 16 MiB default) -> real 16,800,000-byte SAVE_STATE (Worker->Host)
#      and LOAD_STATE (Host->Worker) across reload succeed without PayloadTooLarge CRASH
W_LARGE_OUT="$TMPDIR_E2E/worker_large.out"
W_LARGE_ERR="$TMPDIR_E2E/worker_large.err"
env -u HR_WORKER_LIB timeout 30 "$BIN" --worker --max-payload=20971520 --debounce=80 --poll=30 --timeout=5000 \
  --out="$TMPDIR_E2E/worker_payload_bin" "$TMPDIR_E2E/worker_payload_app" \
  < <(printf 'call hello-max\nsave\nreload\ncall restored-bytes\nquit\n') >"$W_LARGE_OUT" 2>"$W_LARGE_ERR" || {
  cat "$W_LARGE_OUT" >&2
  cat "$W_LARGE_ERR" >&2
  fail "--max-payload=20971520 test exited non-zero"
}
EXPECTED_LARGE_OUT="$(printf 'READY gen=1\nOK hello_max=20971520\nSAVED bytes=16800000 gen=1\nRELOADED gen=2 state_bytes=16800000\nOK restored=16800000\nBYE\n')"
ACTUAL_LARGE_OUT="$(cat "$W_LARGE_OUT")"
if [[ "$ACTUAL_LARGE_OUT" != "$EXPECTED_LARGE_OUT" ]]; then
  echo "Expected --max-payload=20971520 output:" >&2
  printf '%s\n' "$EXPECTED_LARGE_OUT" >&2
  echo "Actual --max-payload=20971520 output:" >&2
  printf '%s\n' "$ACTUAL_LARGE_OUT" >&2
  cat "$W_LARGE_ERR" >&2
  fail "--max-payload=20971520 round-trip mismatch"
fi
echo "PASS: Test 11 (HELLO maxPayload negotiation: small cap ERR without CRASH + >16 MiB bidirectional round-trip)"

echo ""
echo "ALL E2E TESTS PASSED!"
