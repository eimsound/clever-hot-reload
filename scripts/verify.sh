#!/usr/bin/env bash
# Linux verification for clever-hot-reload, from a clean checkout with no sibling repositories.
#
#   scripts/verify.sh               # every core step, in order, stopping at the first failure
#   scripts/verify.sh STEP...       # only these steps, in the order given
#   scripts/verify.sh --list        # print the steps
#   scripts/verify.sh --self-test   # run regression fixtures for test discovery and JSON verdict helpers
#
# Core steps (the default, in this order):
#   prereqs  tools this script needs (clever matching ./clever-toolchain, cargo, rustc, clippy, cc, python3, timeout)
#   fmt      clever fmt --check on every tracked .clvr file
#   check    clever check, one file per process, on .clvr files under src and examples
#   clippy   cargo clippy on native/Cargo.toml (--workspace --all-targets -- -D warnings)
#   native   cargo test on native/Cargo.toml (--workspace)
#   tests    targeted clever test --law --json --all for every `test "..."` block and `law` in src/
#   e2e      ./tests/e2e.sh end-to-end integration suite
# Opt-in steps (never run by default):
#   prove    clever prove src/protocol/protocol.clvr (requires Lean 4 / elan)
#
# Environment:
#   HOT_RELOAD_VERIFY_JOBS      parallel workers for check/tests (1..64; default: min(nproc, 4))
#   HOT_RELOAD_LAW_SAMPLES      property-test sample count per `law` or parameterized `test`
#                               (1..100000; default: 50)
#   HOT_RELOAD_VERIFY_LOG_DIR   parent directory for preserved logs; each run creates a unique
#                               verify-run.XXXXXX subdirectory beneath it (relative to calling
#                               directory; default: temporary directory under TMPDIR, removed on
#                               success)
#   HOT_RELOAD_TIMEOUT_<STEP>   per-command timeout in seconds (1..86400), e.g.
#                               HOT_RELOAD_TIMEOUT_E2E=900
#   CLEVER                      which clever binary to run (default: `clever` on PATH; shim is
#                               unwrapped to the toolchain binary selected for ./clever-toolchain)
set -euo pipefail

caller_dir=$PWD
repo_root=$(cd -- "$(dirname -- "${BASH_SOURCE[0]}")/.." && pwd -P)
cd -- "$repo_root"

CORE_STEPS=(prereqs fmt check clippy native tests e2e)
OPT_IN_STEPS=(prove)

WORKSPACE_MANIFEST=native/Cargo.toml
CHECK_ROOTS=(src examples)
TEST_ROOTS=(src)

MAX_JOBS=64
MAX_LAW_SAMPLES=100000
MAX_TIMEOUT_SECONDS=86400

default_jobs=$(nproc 2>/dev/null || echo 1)
if [ "$default_jobs" -gt 4 ]; then default_jobs=4; fi
jobs=${HOT_RELOAD_VERIFY_JOBS:-$default_jobs}
law_samples=${HOT_RELOAD_LAW_SAMPLES:-50}

die() { echo "verify: $*" >&2; exit 1; }
note() { echo "verify: $*"; }

# A positive integer without a leading zero within [1, max].
# Leading zeros are rejected (`xargs -P 00` means unlimited, `timeout 00` none), and length is
# checked before numeric comparison to prevent 64-bit integer overflow in `[ ... -le ... ]`.
bounded_positive() {
  local value=$1 max=$2
  case "$value" in '' | *[!0-9]* | 0*) return 1 ;; esac
  [ "${#value}" -le 9 ] && [ "$value" -le "$max" ]
}

bounded_positive "$jobs" "$MAX_JOBS" \
  || die "HOT_RELOAD_VERIFY_JOBS must be an integer between 1 and $MAX_JOBS (got '$jobs')"
bounded_positive "$law_samples" "$MAX_LAW_SAMPLES" \
  || die "HOT_RELOAD_LAW_SAMPLES must be an integer between 1 and $MAX_LAW_SAMPLES (got '$law_samples')"

# Per-command timeout for a step: HOT_RELOAD_TIMEOUT_<STEP>, else the default given.
step_timeout() {
  local name="HOT_RELOAD_TIMEOUT_${1^^}"
  local value=${!name:-$2}
  bounded_positive "$value" "$MAX_TIMEOUT_SECONDS" \
    || die "$name must be an integer between 1 and $MAX_TIMEOUT_SECONDS (got '$value')"
  echo "$value"
}

# Files with an extension under the given roots, NUL-separated: tracked plus untracked files that
# are not ignored, so build output never counts.
list_files() {
  local extension=$1 root git_toplevel=""
  shift
  local pathspecs=()
  for root in "$@"; do pathspecs+=("$root/*.$extension"); done
  git_toplevel=$(git rev-parse --show-toplevel 2>/dev/null || true)
  if [ "$git_toplevel" = "$repo_root" ]; then
    git ls-files -z --cached --others --exclude-standard -- "${pathspecs[@]}" \
      | while IFS= read -r -d '' file; do
          if [ -f "$file" ]; then printf '%s\0' "$file"; fi
        done
  else
    find "$@" \( -name target -o -name build -o -name out -o -name .clever -o -name .hot-reload \) -prune \
      -o -type f -name "*.$extension" -print0
  fi
}

# Capture list_files output directly into a run-owned file so list_files's exit status is always
# checked explicitly (never hidden inside process substitution).
collect_files() {
  local out_file=$1 extension=$2
  shift 2
  list_files "$extension" "$@" >"$out_file" \
    || die "failed to enumerate *.$extension files under $*"
}

# Run a short version probe with a bounded timeout and explicit exit-code checking.
probe_version() {
  local label=$1
  shift
  local output
  if ! output=$(timeout --kill-after=10 30 "$@" </dev/null 2>&1); then
    echo "verify: $label version probe failed: $*${output:+ ($output)}" >&2
    return 1
  fi
  if [ -z "$output" ]; then
    echo "verify: $label version probe produced empty output: $*" >&2
    return 1
  fi
  printf '%s\n' "${output%%$'\n'*}"
}

# ---- clever resolution (aligned with ./clever-toolchain) -----------------------------------

lookup_clever() {
  local found=$2
  if [[ $found != */* ]]; then
    found=$(cd -- "$caller_dir" && type -P -- "$found") \
      || { echo "verify: $1 '$2' not found on PATH" >&2; return 1; }
  elif [[ $found != /* ]]; then
    found=$caller_dir/$found
  fi
  if [ ! -f "$found" ] || [ ! -x "$found" ]; then
    echo "verify: $1 '$2' is not an executable file" >&2
    return 1
  fi
  realpath -e -- "$found"
}

unwrap_clever() {
  local label=$1 candidate=$2 output lines directory target
  if ! output=$(cd -- "$repo_root" && timeout 60 "$candidate" toolchain show 2>/dev/null </dev/null); then
    if [[ ${output%%$'\n'*} == *"not installed"* ]]; then
      echo "verify: $label is the clever toolchain shim ($candidate); for $repo_root it says: ${output%%$'\n'*}" >&2
      return 1
    fi
    echo "$candidate"
    return 0
  fi
  lines=$(printf '%s\n' "$output" | wc -l)
  directory=${output#*$'\n'}
  if [ "$lines" -ne 2 ] || [[ ${output%%$'\n'*} != [0-9]*" ("*")" ]] || [[ $directory != /* ]]; then
    echo "verify: $label ($candidate): unexpected 'toolchain show' output from $repo_root:" >&2
    printf '%s\n' "$output" | sed 's/^/    /' >&2
    return 1
  fi
  target=$directory/bin/clever
  if [ ! -f "$target" ] || [ ! -x "$target" ]; then
    echo "verify: $label ($candidate) selects $directory, which has no executable bin/clever" >&2
    return 1
  fi
  target=$(realpath -e -- "$target") || return 1
  if (cd -- "$repo_root" && timeout 60 "$target" toolchain show) >/dev/null 2>&1 </dev/null; then
    echo "verify: $label ($candidate) selects $target, which is itself a toolchain shim" >&2
    return 1
  fi
  echo "verify: $label ($candidate) is the clever toolchain shim; using $target" >&2
  echo "$target"
}

resolve_clever() {
  local chosen="" wanted_version actual_version directory
  command -v timeout >/dev/null || { echo "verify: GNU timeout not found" >&2; return 1; }
  if [ -n "${CLEVER:-}" ]; then
    chosen=$(lookup_clever CLEVER "$CLEVER") || return 1
    chosen=$(unwrap_clever CLEVER "$chosen") || return 1
  else
    chosen=$(lookup_clever "clever on PATH" clever) \
      || { echo "verify: set CLEVER or put the pinned clever on PATH (see scripts/install-clever.sh)" >&2; return 1; }
    chosen=$(unwrap_clever "clever on PATH" "$chosen") || return 1
  fi
  wanted_version=$(sed -e 's/#.*//' -e 's/[[:space:]]//g' "$repo_root/clever-toolchain" | grep -v '^$' | head -n 1)
  [ -n "$wanted_version" ] || { echo "verify: $repo_root/clever-toolchain names no version" >&2; return 1; }
  for directory in / "$repo_root"; do
    actual_version=$(cd -- "$directory" && timeout 60 "$chosen" --version </dev/null) \
      || { echo "verify: '$chosen --version' failed in $directory" >&2; return 1; }
    case "$actual_version" in
      "clever $wanted_version "* | "clever $wanted_version") ;;
      *)
        echo "verify: clever-toolchain pins $wanted_version but '$chosen --version' in $directory says: $actual_version" >&2
        return 1
        ;;
    esac
  done
  echo "$chosen"
}

cargo_lock_flags() {
  if [ -f "$repo_root/native/Cargo.lock" ]; then
    echo "--locked"
  fi
}

# ---- test discovery and JSON verdict helpers -----------------------------------------------

write_test_helpers() {
  local discover_script=$1 verdict_script=$2

  cat >"$discover_script" <<'PY'
from dataclasses import dataclass
import json
import sys


KEYWORDS = frozenset(
    {
        "const",
        "data",
        "fun",
        "export",
        "extern",
        "law",
        "val",
        "var",
        "if",
        "else",
        "when",
        "for",
        "in",
        "until",
        "return",
        "true",
        "false",
        "mut",
        "while",
        "break",
        "enum",
        "null",
        "is",
    }
)

# Top-level declaration visibility modifiers stripped by Clever/Syntax/Parse/Packages.lean.
VISIBILITY_MODIFIERS = frozenset({"private", "internal", "transparent"})

# Tokens after which Clever's parser skips newlines without starting a new declaration.
CONTINUATION_KINDS = frozenset({"EQ", "COLON", "ARROW", "COMMA", "DOT", "STAR", "OP"})
CONTINUATION_WORDS = frozenset({"else", "requires", "ensures", "decreases", "where"})

# Operators sorted longest-first (mirrors Clever/Syntax/Lexer.lean `operators`).
OPERATORS: tuple[tuple[str, str], ...] = (
    ("+%=", "OP"),
    ("-%=", "OP"),
    ("*%=", "OP"),
    ("<<=", "OP"),
    (">>=", "OP"),
    ("+%", "OP"),
    ("-%", "OP"),
    ("*%", "OP"),
    ("+=", "OP"),
    ("-=", "OP"),
    ("*=", "OP"),
    ("/=", "OP"),
    ("%=", "OP"),
    ("&=", "OP"),
    ("|=", "OP"),
    ("^=", "OP"),
    ("<<", "OP"),
    (">>", "OP"),
    ("<=", "OP"),
    (">=", "OP"),
    ("==", "OP"),
    ("!=", "OP"),
    ("&&", "OP"),
    ("||", "OP"),
    ("->", "ARROW"),
    ("?.", "OP"),
    ("?:", "OP"),
    ("?", "QUESTION"),
    ("+", "OP"),
    ("-", "OP"),
    ("*", "STAR"),
    ("/", "OP"),
    ("%", "OP"),
    ("&", "OP"),
    ("|", "OP"),
    ("^", "OP"),
    ("~", "OP"),
    ("<", "OP"),
    (">", "OP"),
    ("=", "EQ"),
    ("!", "BANG"),
    ("(", "LPAREN"),
    (")", "RPAREN"),
    ("{", "LBRACE"),
    ("}", "RBRACE"),
    ("[", "LBRACKET"),
    ("]", "RBRACKET"),
    (",", "COMMA"),
    (":", "COLON"),
    (";", "SEMI"),
    (".", "DOT"),
)


@dataclass(frozen=True)
class Token:
    kind: str
    text: str
    line: int
    start: int
    plain_value: str | None = None
    has_interp: bool = False
    has_nul: bool = False


def is_ident_start(ch: str) -> bool:
    return ch.isalpha() or ch == "_"


def is_ident_char(ch: str) -> bool:
    return ch.isalnum() or ch == "_"


def is_hex_digit(ch: str) -> bool:
    return ("0" <= ch <= "9") or ("a" <= ch <= "f") or ("A" <= ch <= "F")


def line_text_at(source: str, index: int) -> str:
    if index >= len(source):
        index = max(0, len(source) - 1)
    start = source.rfind("\n", 0, index) + 1
    end = source.find("\n", index)
    if end == -1:
        end = len(source)
    return source[start:end]


def count_indent_at_line_start(source: str, line_start: int) -> int:
    cursor = line_start
    length = len(source)
    while cursor < length and source[cursor] in (" ", "\t"):
        cursor += 1
    return cursor - line_start


def skip_block_comment(
    source: str, index: int, line: int, filepath: str
) -> tuple[int, int, bool]:
    # index points at "/*"; mirrors Clever/Syntax/Lexer.lean `skipBlockBody`.
    length = len(source)
    start_line = line
    cursor = index + 2
    depth = 1
    saw_newline = False
    while cursor < length and depth > 0:
        if source[cursor] == "/" and cursor + 1 < length and source[cursor + 1] == "*":
            depth += 1
            cursor += 2
        elif source[cursor] == "*" and cursor + 1 < length and source[cursor + 1] == "/":
            depth -= 1
            cursor += 2
        else:
            if source[cursor] == "\n":
                line += 1
                saw_newline = True
            cursor += 1
    if depth != 0:
        sys.exit(f"verify: {filepath}:{start_line}: unterminated block comment")
    return cursor, line, saw_newline


def lex_string_literal(
    source: str, index: int, line: int, filepath: str
) -> tuple[Token, int]:
    # index points at opening '"'; mirrors Clever/Syntax/Lexer.lean `lexString`.
    length = len(source)
    cursor = index + 1
    chars: list[str] = []
    has_interp = False
    has_nul = False
    while cursor < length:
        ch = source[cursor]
        if ch == "\n":
            sys.exit(f"verify: {filepath}:{line}: unterminated string literal")
        if ch == '"':
            plain = None if has_interp else "".join(chars)
            return (
                Token(
                    kind="STRING",
                    text=source[index : cursor + 1],
                    line=line,
                    start=index,
                    plain_value=plain,
                    has_interp=has_interp,
                    has_nul=has_nul,
                ),
                cursor + 1,
            )
        if ch == "\\":
            if cursor + 1 >= length or source[cursor + 1] == "\n":
                sys.exit(
                    f"verify: {filepath}:{line}: unterminated escape in string literal"
                )
            escape = source[cursor + 1]
            if escape == "n":
                chars.append("\n")
                cursor += 2
            elif escape == "t":
                chars.append("\t")
                cursor += 2
            elif escape == "r":
                chars.append("\r")
                cursor += 2
            elif escape == "0":
                chars.append("\0")
                has_nul = True
                cursor += 2
            elif escape == "\\":
                chars.append("\\")
                cursor += 2
            elif escape == '"':
                chars.append('"')
                cursor += 2
            elif escape == "$":
                chars.append("$")
                cursor += 2
            elif escape == "x":
                if cursor + 3 >= length or not (
                    is_hex_digit(source[cursor + 2])
                    and is_hex_digit(source[cursor + 3])
                ):
                    sys.exit(
                        f"verify: {filepath}:{line}: invalid \\x escape in string literal"
                    )
                code = int(source[cursor + 2 : cursor + 4], 16)
                if code >= 128:
                    sys.exit(
                        f"verify: {filepath}:{line}: \\x escape in string literal must be below 0x80"
                    )
                if code == 0:
                    has_nul = True
                chars.append(chr(code))
                cursor += 4
            else:
                sys.exit(
                    f"verify: {filepath}:{line}: unknown escape '\\{escape}' in string literal"
                )
            continue
        if ch == "$":
            has_interp = True
            if cursor + 1 < length and source[cursor + 1] == "{":
                cursor += 2
                brace_start = cursor
                depth = 1
                while cursor < length and depth > 0:
                    inner = source[cursor]
                    if inner == "\n":
                        sys.exit(
                            f"verify: {filepath}:{line}: unterminated string interpolation"
                        )
                    if inner == '"':
                        sys.exit(
                            f"verify: {filepath}:{line}: string literal inside ${{..}} is not supported"
                        )
                    if inner == "{":
                        depth += 1
                    elif inner == "}":
                        depth -= 1
                    cursor += 1
                if depth != 0:
                    sys.exit(
                        f"verify: {filepath}:{line}: unterminated string interpolation"
                    )
                if not source[brace_start : cursor - 1].strip():
                    sys.exit(
                        f"verify: {filepath}:{line}: empty ${{}} in string literal"
                    )
                continue
            if cursor + 1 < length and is_ident_start(source[cursor + 1]):
                cursor += 2
                while cursor < length and is_ident_char(source[cursor]):
                    cursor += 1
                continue
            sys.exit(
                f"verify: {filepath}:{line}: bare '$' in string literal (write '\\$' for a literal dollar sign)"
            )
        if ch == "\0":
            has_nul = True
        chars.append(ch)
        cursor += 1
    sys.exit(f"verify: {filepath}:{line}: unterminated string literal")


def lex_bytes_literal(
    source: str, index: int, line: int, filepath: str
) -> tuple[Token, int]:
    # index points at 'b' or 'x' before '"'; mirrors Clever/Syntax/Lexer.lean `lexBytes`.
    length = len(source)
    is_hex = source[index] == "x"
    cursor = index + 2
    while cursor < length:
        ch = source[cursor]
        if ch == "\n":
            sys.exit(f"verify: {filepath}:{line}: unterminated byte-string literal")
        if ch == '"':
            return (
                Token(
                    kind="BYTES",
                    text=source[index : cursor + 1],
                    line=line,
                    start=index,
                ),
                cursor + 1,
            )
        if is_hex:
            if ch != "_" and not is_hex_digit(ch):
                sys.exit(
                    f"verify: {filepath}:{line}: invalid hex digit '{ch}' in x\"..\""
                )
            cursor += 1
        elif ch == "\\":
            if cursor + 1 >= length or source[cursor + 1] == "\n":
                sys.exit(
                    f"verify: {filepath}:{line}: unterminated escape in byte-string literal"
                )
            escape = source[cursor + 1]
            if escape in ("n", "t", "r", "0", "\\", '"'):
                cursor += 2
            elif escape == "x":
                if cursor + 3 >= length or not (
                    is_hex_digit(source[cursor + 2])
                    and is_hex_digit(source[cursor + 3])
                ):
                    sys.exit(
                        f"verify: {filepath}:{line}: invalid \\x escape in byte-string literal"
                    )
                cursor += 4
            else:
                sys.exit(
                    f"verify: {filepath}:{line}: unknown escape '\\{escape}' in byte-string literal"
                )
        else:
            cursor += 1
    sys.exit(f"verify: {filepath}:{line}: unterminated byte-string literal")


def lex_attribute(
    source: str, index: int, line: int, filepath: str
) -> tuple[Token, int]:
    # index points at '@'; mirrors Clever/Syntax/Lexer.lean `lexAttr`.
    length = len(source)
    name_start = index + 1
    if name_start >= length or not is_ident_start(source[name_start]):
        sys.exit(f"verify: {filepath}:{line}: expected an attribute name after '@'")
    cursor = name_start + 1
    while cursor < length and is_ident_char(source[cursor]):
        cursor += 1
    name = source[name_start:cursor]
    if name in ("limits", "budget", "sandbox"):
        return Token(kind="ATTR", text=source[index:cursor], line=line, start=index), cursor
    if name == "derive" and cursor < length and source[cursor] == "(":
        close_index = cursor + 1
        while close_index < length and source[close_index] not in (")", "\n"):
            close_index += 1
        if close_index >= length or source[close_index] != ")":
            sys.exit(
                f"verify: {filepath}:{line}: '@derive(': expected ')' on the same line"
            )
        return (
            Token(kind="ATTR", text=source[index : close_index + 1], line=line, start=index),
            close_index + 1,
        )
    if cursor < length and source[cursor] == "(":
        if cursor + 1 < length and (
            is_ident_start(source[cursor + 1]) or source[cursor + 1].isdigit()
        ):
            arg_end = cursor + 1
            while arg_end < length and is_ident_char(source[arg_end]):
                arg_end += 1
            if arg_end < length and source[arg_end] == ")":
                return (
                    Token(
                        kind="ATTR",
                        text=source[index : arg_end + 1],
                        line=line,
                        start=index,
                    ),
                    arg_end + 1,
                )
            sys.exit(
                f"verify: {filepath}:{line}: '@{name}(': expected ')' after attribute argument"
            )
        if cursor + 1 >= length or source[cursor + 1] != '"':
            sys.exit(
                f"verify: {filepath}:{line}: '@{name}(': expected string or word argument"
            )
        close_index = cursor + 2
        while close_index < length and source[close_index] != "\n":
            if source[close_index] == '"':
                if close_index + 1 < length and source[close_index + 1] == ")":
                    return (
                        Token(
                            kind="ATTR",
                            text=source[index : close_index + 2],
                            line=line,
                            start=index,
                        ),
                        close_index + 2,
                    )
                break
            close_index += 1
        sys.exit(
            f"verify: {filepath}:{line}: '@{name}(\"': expected '\")' on the same line"
        )
    return Token(kind="ATTR", text=source[index:cursor], line=line, start=index), cursor


def lex_number(source: str, index: int, after_dot: bool) -> int:
    # Mirrors Clever/Syntax/Lexer.lean `floatAt?` / `lexNumber`.
    length = len(source)
    if not after_dot and not (
        source[index] == "0"
        and index + 1 < length
        and source[index + 1] in ("x", "X", "b", "B")
    ):
        cursor = index
        while cursor < length and (source[cursor].isdigit() or source[cursor] == "_"):
            cursor += 1
        has_dot = False
        if (
            cursor < length
            and source[cursor] == "."
            and cursor + 1 < length
            and source[cursor + 1].isdigit()
        ):
            has_dot = True
            cursor += 1
            while cursor < length and (
                source[cursor].isdigit() or source[cursor] == "_"
            ):
                cursor += 1
        has_exp = False
        exp_start = cursor
        if cursor < length and source[cursor] in ("e", "E"):
            exp_cursor = cursor + 1
            if exp_cursor < length and source[exp_cursor] in ("+", "-"):
                exp_cursor += 1
            if exp_cursor < length and source[exp_cursor].isdigit():
                has_exp = True
                cursor = exp_cursor
                while cursor < length and (
                    source[cursor].isdigit() or source[cursor] == "_"
                ):
                    cursor += 1
            else:
                cursor = exp_start
        suffix_end = cursor
        while suffix_end < length and is_ident_char(source[suffix_end]):
            suffix_end += 1
        suffix = source[cursor:suffix_end]
        if has_dot or has_exp or suffix in ("f32", "f64"):
            return suffix_end
    cursor = index
    while cursor < length and is_ident_char(source[cursor]):
        cursor += 1
    return cursor


def proof_by_end(source: str, word_end_index: int) -> int | None:
    length = len(source)
    cursor = word_end_index
    while cursor < length and source[cursor] in (" ", "\t"):
        cursor += 1
    if cursor == word_end_index:
        return None
    if source.startswith("by", cursor) and (
        cursor + 2 >= length or not is_ident_char(source[cursor + 2])
    ):
        return cursor + 2
    return None


def skip_proof_block(
    source: str, word_start: int, after_header: int, line: int
) -> tuple[int, int]:
    # Mirrors Clever/Syntax/Lexer.lean `lexProof` / `proofBlock`: returns the index of the '\n'
    # ending the last included line (or len(source) at EOF) so that the '\n' still lexes as NEWLINE.
    length = len(source)
    line_start = source.rfind("\n", 0, word_start) + 1
    base_indent = count_indent_at_line_start(source, line_start)
    first_nl = source.find("\n", after_header)
    if first_nl == -1:
        return length, line
    end_index = first_nl
    end_line = line
    cursor = first_nl + 1
    current_line = line + 1
    while cursor < length:
        next_nl = source.find("\n", cursor)
        line_end = length if next_nl == -1 else next_nl
        segment = source[cursor:line_end]
        if not segment.strip():
            if next_nl == -1:
                break
            cursor = next_nl + 1
            current_line += 1
            continue
        indent = count_indent_at_line_start(source, cursor)
        if indent > base_indent:
            end_index = line_end
            end_line = current_line
            if next_nl == -1:
                break
            cursor = next_nl + 1
            current_line += 1
            continue
        break
    return end_index, end_line


def tokenize(source: str, filepath: str) -> list[Token]:
    tokens: list[Token] = []
    length = len(source)
    index = 0
    line = 1
    in_law = False
    in_inv = False

    def push_newline(nl_line: int, nl_start: int) -> None:
        if not tokens or tokens[-1].kind != "NEWLINE":
            tokens.append(Token(kind="NEWLINE", text="\n", line=nl_line, start=nl_start))

    while index < length:
        ch = source[index]
        if ch == "\n":
            push_newline(line, index)
            line += 1
            index += 1
            continue
        if ch in (" ", "\t", "\r"):
            index += 1
            continue
        if ch == "/" and index + 1 < length and source[index + 1] == "/":
            nl = source.find("\n", index + 2)
            index = length if nl == -1 else nl
            continue
        if ch == "/" and index + 1 < length and source[index + 1] == "*":
            start_line = line
            start_index = index
            index, line, saw_newline = skip_block_comment(source, index, line, filepath)
            if saw_newline:
                push_newline(start_line, start_index)
            continue
        if ch.isdigit():
            after_dot = bool(tokens) and tokens[-1].kind == "DOT"
            end_index = lex_number(source, index, after_dot)
            tokens.append(
                Token(
                    kind="NUMBER",
                    text=source[index:end_index],
                    line=line,
                    start=index,
                )
            )
            index = end_index
            continue
        if ch in ("b", "x") and index + 1 < length and source[index + 1] == '"':
            tok, index = lex_bytes_literal(source, index, line, filepath)
            tokens.append(tok)
            continue
        if ch == '"':
            tok, index = lex_string_literal(source, index, line, filepath)
            tokens.append(tok)
            continue
        if is_ident_start(ch):
            word_start = index
            index += 1
            while index < length and is_ident_char(source[index]):
                index += 1
            word = source[word_start:index]
            if word == "proof" and in_law:
                after_by = proof_by_end(source, index)
                if after_by is not None:
                    proof_line = line
                    index, line = skip_proof_block(source, word_start, after_by, line)
                    tokens.append(
                        Token(kind="PROOF", text="proof by ...", line=proof_line, start=word_start)
                    )
                    in_law = False
                    in_inv = False
                    continue
                if in_inv:
                    line_end = source.find("\n", index)
                    tail = source[index : (length if line_end == -1 else line_end)]
                    if not tail.strip():
                        proof_line = line
                        index, line = skip_proof_block(source, word_start, index, line)
                        tokens.append(
                            Token(kind="PROOF", text="proof ...", line=proof_line, start=word_start)
                        )
                        in_law = False
                        in_inv = False
                        continue
            elif word == "exists" and in_law:
                after_by = proof_by_end(source, index)
                if after_by is not None:
                    proof_line = line
                    index, line = skip_proof_block(source, word_start, after_by, line)
                    tokens.append(
                        Token(kind="PROOF", text="exists by ...", line=proof_line, start=word_start)
                    )
                    in_law = False
                    continue
            tokens.append(Token(kind="WORD", text=word, line=line, start=word_start))
            if word == "law":
                in_law = True
            elif word in ("const", "data", "fun", "export", "extern"):
                in_law = False
            elif word == "ensures":
                in_law = True
            elif word == "invariant":
                in_law = True
                in_inv = True
            continue
        if ch == "@":
            tok, index = lex_attribute(source, index, line, filepath)
            tokens.append(tok)
            continue

        matched_op = False
        for op_text, op_kind in OPERATORS:
            if source.startswith(op_text, index):
                tokens.append(Token(kind=op_kind, text=op_text, line=line, start=index))
                index += len(op_text)
                matched_op = True
                break
        if matched_op:
            continue

        sys.exit(
            f"verify: {filepath}:{line}: unexpected character {ch!r}: "
            f"{line_text_at(source, index).strip()}"
        )

    tokens.append(Token(kind="EOF", text="", line=line, start=length))
    return tokens


def skip_header(tokens: list[Token], filepath: str, source: str) -> int:
    # Mirrors Clever/Syntax/Parse/Packages.lean `splitHeader`: skip optional `package a.b` and
    # zero or more `[public] import ...` lines so `test` in package/import paths never collides
    # with top-level declaration scanning.
    count = len(tokens)
    cursor = 0

    def skip_newlines(idx: int) -> int:
        while idx < count and tokens[idx].kind == "NEWLINE":
            idx += 1
        return idx

    def consume_dotted(idx: int, what: str) -> tuple[int, bool]:
        while True:
            tok = tokens[idx]
            if tok.kind != "WORD" or tok.text in KEYWORDS:
                sys.exit(
                    f"verify: {filepath}:{tok.line}: expected {what}, got {tok.text!r}: "
                    f"{line_text_at(source, tok.start).strip()}"
                )
            idx += 1
            if tokens[idx].kind != "DOT":
                return idx, False
            next_tok = tokens[idx + 1]
            if next_tok.kind in ("STAR", "LBRACE"):
                return idx + 1, True
            idx += 1

    def consume_line_end(idx: int, what: str) -> int:
        tok = tokens[idx]
        if tok.kind in ("NEWLINE", "SEMI"):
            return idx + 1
        if tok.kind == "EOF":
            return idx
        sys.exit(
            f"verify: {filepath}:{tok.line}: expected newline or ';' after {what}, got {tok.text!r}: "
            f"{line_text_at(source, tok.start).strip()}"
        )

    cursor = skip_newlines(cursor)
    if tokens[cursor].kind == "WORD" and tokens[cursor].text == "package":
        pkg_tok = tokens[cursor]
        cursor, has_selector = consume_dotted(cursor + 1, "package name after 'package'")
        if has_selector:
            sys.exit(
                f"verify: {filepath}:{pkg_tok.line}: package name cannot use '*' or '{{..}}'"
            )
        cursor = skip_newlines(consume_line_end(cursor, "package header"))

    while (
        tokens[cursor].kind == "WORD" and tokens[cursor].text == "import"
    ) or (
        tokens[cursor].kind == "WORD"
        and tokens[cursor].text == "public"
        and tokens[cursor + 1].kind == "WORD"
        and tokens[cursor + 1].text == "import"
    ):
        if tokens[cursor].text == "public":
            cursor += 1
        cursor, has_selector = consume_dotted(cursor + 1, "import path after 'import'")
        if has_selector:
            if tokens[cursor].kind == "STAR":
                cursor += 1
            else:
                # `{ name [as alias], ... }`
                cursor += 1
                while True:
                    cursor = skip_newlines(cursor)
                    tok = tokens[cursor]
                    if tok.kind == "RBRACE":
                        cursor += 1
                        break
                    if tok.kind != "WORD" or tok.text in KEYWORDS:
                        sys.exit(
                            f"verify: {filepath}:{tok.line}: expected imported name in import list, "
                            f"got {tok.text!r}: {line_text_at(source, tok.start).strip()}"
                        )
                    cursor += 1
                    if tokens[cursor].kind == "WORD" and tokens[cursor].text == "as":
                        alias_tok = tokens[cursor + 1]
                        if alias_tok.kind != "WORD" or alias_tok.text in KEYWORDS:
                            sys.exit(
                                f"verify: {filepath}:{alias_tok.line}: expected alias name after 'as'"
                            )
                        cursor += 2
                    cursor = skip_newlines(cursor)
                    if tokens[cursor].kind == "COMMA":
                        cursor += 1
                    elif tokens[cursor].kind == "RBRACE":
                        cursor += 1
                        break
                    else:
                        bad = tokens[cursor]
                        sys.exit(
                            f"verify: {filepath}:{bad.line}: expected ',' or '}}' in import list, "
                            f"got {bad.text!r}"
                        )
        else:
            if tokens[cursor].kind == "WORD" and tokens[cursor].text == "as":
                alias_tok = tokens[cursor + 1]
                if alias_tok.kind != "WORD" or alias_tok.text in KEYWORDS:
                    sys.exit(
                        f"verify: {filepath}:{alias_tok.line}: expected alias name after 'as'"
                    )
                cursor += 2
        cursor = skip_newlines(consume_line_end(cursor, "import header"))

    return cursor


def scan_balanced_parens_tokens(
    tokens: list[Token], lparen_index: int, filepath: str, source: str
) -> tuple[int, bool]:
    # lparen_index points at LPAREN. Returns (index_after_rparen, has_params).
    start_tok = tokens[lparen_index]
    cursor = lparen_index + 1
    depth = 1
    has_params = False
    while cursor < len(tokens) and depth > 0:
        tok = tokens[cursor]
        if tok.kind == "EOF":
            break
        if tok.kind == "LPAREN":
            has_params = True
            depth += 1
        elif tok.kind == "RPAREN":
            depth -= 1
            if depth == 0:
                return cursor + 1, has_params
        elif tok.kind != "NEWLINE":
            has_params = True
        cursor += 1
    sys.exit(
        f"verify: {filepath}:{start_tok.line}: unterminated parameter list: "
        f"{line_text_at(source, start_tok.start).strip()}"
    )


def is_continuation_token(tok: Token | None) -> bool:
    if tok is None:
        return False
    if tok.kind in CONTINUATION_KINDS:
        return True
    if tok.kind == "WORD" and tok.text in CONTINUATION_WORDS:
        return True
    return False


def scan_file(filepath: str) -> list[dict[str, object]]:
    try:
        with open(filepath, "r", encoding="utf-8") as fh:
            source = fh.read()
    except OSError as exc:
        sys.exit(f"verify: cannot read {filepath}: {exc}")

    tokens = tokenize(source, filepath)
    cursor = skip_header(tokens, filepath, source)

    cases: list[dict[str, object]] = []
    seen: set[tuple[str, str]] = set()

    brace_depth = 0
    paren_depth = 0
    bracket_depth = 0
    at_decl_start = True
    prev_sig: Token | None = None

    while cursor < len(tokens):
        tok = tokens[cursor]
        if tok.kind == "EOF":
            break

        at_top = brace_depth == 0 and paren_depth == 0 and bracket_depth == 0

        if tok.kind == "NEWLINE":
            if at_top:
                at_decl_start = not is_continuation_token(prev_sig)
            cursor += 1
            continue

        if tok.kind == "SEMI":
            if at_top:
                at_decl_start = True
                prev_sig = None
            cursor += 1
            continue

        if tok.kind == "LBRACE":
            brace_depth += 1
            at_decl_start = False
            prev_sig = tok
            cursor += 1
            continue
        if tok.kind == "RBRACE":
            if brace_depth == 0:
                sys.exit(
                    f"verify: {filepath}:{tok.line}: unmatched '}}': "
                    f"{line_text_at(source, tok.start).strip()}"
                )
            brace_depth -= 1
            at_decl_start = False
            prev_sig = tok
            cursor += 1
            continue
        if tok.kind == "LPAREN":
            paren_depth += 1
            at_decl_start = False
            prev_sig = tok
            cursor += 1
            continue
        if tok.kind == "RPAREN":
            if paren_depth == 0:
                sys.exit(
                    f"verify: {filepath}:{tok.line}: unmatched ')': "
                    f"{line_text_at(source, tok.start).strip()}"
                )
            paren_depth -= 1
            at_decl_start = False
            prev_sig = tok
            cursor += 1
            continue
        if tok.kind == "LBRACKET":
            bracket_depth += 1
            at_decl_start = False
            prev_sig = tok
            cursor += 1
            continue
        if tok.kind == "RBRACKET":
            if bracket_depth == 0:
                sys.exit(
                    f"verify: {filepath}:{tok.line}: unmatched ']': "
                    f"{line_text_at(source, tok.start).strip()}"
                )
            bracket_depth -= 1
            at_decl_start = False
            prev_sig = tok
            cursor += 1
            continue

        if at_top:
            # Strip Clever top-level visibility modifiers (`private`, `internal`, `transparent`)
            # exactly as Clever/Syntax/Parse/Packages.lean `stripModifiers` does.
            if at_decl_start and tok.kind == "WORD" and tok.text in VISIBILITY_MODIFIERS:
                seen_mods: set[str] = {tok.text}
                mod_cursor = cursor + 1
                while (
                    tokens[mod_cursor].kind == "WORD"
                    and tokens[mod_cursor].text in VISIBILITY_MODIFIERS
                ):
                    seen_mods.add(tokens[mod_cursor].text)
                    mod_cursor += 1
                if "private" in seen_mods and "internal" in seen_mods:
                    sys.exit(
                        f"verify: {filepath}:{tok.line}: 'private' and 'internal' cannot be combined: "
                        f"{line_text_at(source, tok.start).strip()}"
                    )
                if tokens[mod_cursor].kind in ("NEWLINE", "SEMI", "EOF"):
                    sys.exit(
                        f"verify: {filepath}:{tok.line}: '{tok.text}' must be followed by a "
                        f"declaration on the same line: {line_text_at(source, tok.start).strip()}"
                    )
                cursor = mod_cursor
                # Keep `at_decl_start = True` for the declaration token immediately following.
                continue

            if at_decl_start and tok.kind == "ATTR":
                prev_sig = tok
                cursor += 1
                # Attributes precede a declaration on the same line or the next line.
                continue

            # `law` is a reserved keyword in Clever and can only appear at depth 0 as a top-level
            # `law <name>[(params)]: <claim>` declaration.
            if tok.kind == "WORD" and tok.text == "law":
                name_tok = tokens[cursor + 1]
                if name_tok.kind != "WORD" or name_tok.text in KEYWORDS:
                    sys.exit(
                        f"verify: {filepath}:{tok.line}: unrecognized top-level law declaration "
                        f"(expected law name): {line_text_at(source, tok.start).strip()}"
                    )
                law_name = name_tok.text
                next_cursor = cursor + 2
                has_params = False
                if tokens[next_cursor].kind == "LPAREN":
                    next_cursor, has_params = scan_balanced_parens_tokens(
                        tokens, next_cursor, filepath, source
                    )
                if tokens[next_cursor].kind != "COLON":
                    sys.exit(
                        f"verify: {filepath}:{tok.line}: unrecognized top-level law declaration "
                        f"(expected ':' after law header): {line_text_at(source, tok.start).strip()}"
                    )
                key = ("law", law_name)
                if key in seen:
                    sys.exit(f"verify: {filepath}:{tok.line}: duplicate law '{law_name}'")
                seen.add(key)
                cases.append(
                    {
                        "kind": "law",
                        "has_params": has_params,
                        "file": filepath,
                        "name": law_name,
                    }
                )
                prev_sig = tokens[next_cursor]
                at_decl_start = False
                cursor = next_cursor + 1
                continue

            # `test` is contextual: at depth 0, treat it as a test declaration whenever it starts
            # a declaration OR is immediately followed by a string literal (no other valid Clever
            # syntax places a string literal directly after identifier `test` at depth 0).
            if tok.kind == "WORD" and tok.text == "test":
                next_tok = tokens[cursor + 1]
                if at_decl_start or next_tok.kind == "STRING":
                    if next_tok.kind != "STRING":
                        sys.exit(
                            f"verify: {filepath}:{tok.line}: unrecognized top-level test declaration "
                            f"(expected quoted test name): {line_text_at(source, tok.start).strip()}"
                        )
                    if next_tok.has_interp or next_tok.plain_value is None:
                        sys.exit(
                            f"verify: {filepath}:{next_tok.line}: test name must be a plain string "
                            f"without interpolation: {line_text_at(source, next_tok.start).strip()}"
                        )
                    if next_tok.has_nul:
                        sys.exit(
                            f"verify: {filepath}:{next_tok.line}: test name must not contain a NUL byte: "
                            f"{line_text_at(source, next_tok.start).strip()}"
                        )
                    test_name = next_tok.plain_value
                    if not test_name.strip():
                        sys.exit(
                            f"verify: {filepath}:{next_tok.line}: test name must not be empty: "
                            f"{line_text_at(source, next_tok.start).strip()}"
                        )
                    next_cursor = cursor + 2
                    has_params = False
                    if tokens[next_cursor].kind == "LPAREN":
                        next_cursor, has_params = scan_balanced_parens_tokens(
                            tokens, next_cursor, filepath, source
                        )
                    while tokens[next_cursor].kind == "NEWLINE":
                        next_cursor += 1
                    if tokens[next_cursor].kind != "LBRACE":
                        sys.exit(
                            f"verify: {filepath}:{tok.line}: unrecognized top-level test declaration "
                            f"(expected '{{' after test header): {line_text_at(source, tok.start).strip()}"
                        )
                    key = ("test", test_name)
                    if key in seen:
                        sys.exit(f"verify: {filepath}:{tok.line}: duplicate test '{test_name}'")
                    seen.add(key)
                    cases.append(
                        {
                            "kind": "test",
                            "has_params": has_params,
                            "file": filepath,
                            "name": test_name,
                        }
                    )
                    # Leave cursor at '{' so the main loop tracks brace_depth accurately.
                    at_decl_start = False
                    prev_sig = tok
                    cursor = next_cursor
                    continue

        at_decl_start = False
        prev_sig = tok
        cursor += 1

    if brace_depth != 0 or paren_depth != 0 or bracket_depth != 0:
        sys.exit(
            f"verify: {filepath}: unclosed delimiter(s) at end of file "
            f"(brace={brace_depth}, paren={paren_depth}, bracket={bracket_depth})"
        )

    return cases


def main() -> None:
    if len(sys.argv) != 5:
        sys.exit("usage: discover-tests.py <files.nul> <cases.json> <cases.nul> <summary.txt>")
    files_nul, cases_json, cases_nul, summary_txt = sys.argv[1:5]

    with open(files_nul, "rb") as fh:
        raw = fh.read()
    files = [entry.decode("utf-8") for entry in raw.split(b"\0") if entry]
    if not files:
        sys.exit("verify: no .clvr files enumerated for test discovery")

    all_cases: list[dict[str, object]] = []
    for filepath in files:
        all_cases.extend(scan_file(filepath))

    with open(cases_json, "w", encoding="utf-8") as fh:
        json.dump(all_cases, fh, indent=2)
        fh.write("\n")

    with open(cases_nul, "wb") as fh:
        for idx, item in enumerate(all_cases):
            fields = [
                str(idx),
                str(item["kind"]),
                "1" if item["has_params"] else "0",
                str(item["file"]),
                str(item["name"]),
            ]
            for field in fields:
                fh.write(field.encode("utf-8") + b"\0")

    test_count = sum(1 for item in all_cases if item["kind"] == "test")
    law_count = sum(1 for item in all_cases if item["kind"] == "law")
    with open(summary_txt, "w", encoding="utf-8") as fh:
        fh.write(f"{len(all_cases)} {test_count} {law_count}\n")


if __name__ == "__main__":
    main()
PY

  cat >"$verdict_script" <<'PY'
import json
import sys


def fail(reason: str) -> None:
    sys.stderr.write(f"verdict failed: {reason}\n")
    sys.exit(1)


def is_positive_int(value: object) -> bool:
    return type(value) is int and value > 0


def format_extra(entry: dict[str, object]) -> str:
    parts: list[str] = []
    message = entry.get("message")
    if isinstance(message, str) and message:
        parts.append(f"message={message!r}")
    counterexample = entry.get("counterexample")
    if isinstance(counterexample, dict) and counterexample:
        parts.append(f"counterexample={counterexample!r}")
    return f" ({', '.join(parts)})" if parts else ""


def main() -> None:
    if len(sys.argv) != 4:
        fail("usage: verify-test-json.py <kind> <name> <json_path>")
    kind, name, json_path = sys.argv[1:4]
    if kind not in ("test", "law"):
        fail(f"unexpected kind {kind!r}")

    try:
        with open(json_path, "r", encoding="utf-8") as fh:
            raw = fh.read()
    except OSError as exc:
        fail(f"cannot read JSON output {json_path}: {exc}")

    if not raw.strip():
        fail("clever test produced empty JSON output")

    try:
        data = json.loads(raw)
    except json.JSONDecodeError as exc:
        fail(f"invalid JSON output: {exc}")

    if not isinstance(data, dict):
        fail(f"expected top-level JSON object, got {type(data).__name__}")

    proven = data.get("proven")
    if not isinstance(proven, list):
        fail("missing or non-list 'proven' field in JSON output")
    if proven:
        fail(f"expected no skipped proven laws with --all, got proven={proven!r}")

    tests = data.get("tests")
    laws = data.get("laws")
    if not isinstance(tests, list) or not isinstance(laws, list):
        fail("missing or non-list 'tests'/'laws' fields in JSON output")

    # Reject any non-ok entry anywhere in the report (e.g. untested/fail/error).
    for bucket_name, bucket, label_key in (("tests", tests, "test"), ("laws", laws, "name")):
        for entry in bucket:
            if not isinstance(entry, dict):
                fail(f"non-object entry in '{bucket_name}': {entry!r}")
            status = entry.get("status")
            if status != "ok":
                entry_name = entry.get(label_key, "<unknown>")
                fail(
                    f"{bucket_name} entry {entry_name!r} has status={status!r}, "
                    f"inputs={entry.get('inputs')!r}, accepted={entry.get('accepted')!r}"
                    f"{format_extra(entry)}"
                )

    if kind == "test":
        matches = [entry for entry in tests if entry.get("test") == name]
        if len(matches) != 1:
            fail(f"expected 1 matching test entry for {name!r}, found {len(matches)}")
        entry = matches[0]
        if not is_positive_int(entry.get("inputs")):
            fail(
                f"test {name!r} reported inputs={entry.get('inputs')!r} (expected > 0)"
                f"{format_extra(entry)}"
            )
    else:
        matches = [
            entry
            for entry in laws
            if entry.get("name") == name and entry.get("kind") == "law"
        ]
        if len(matches) != 1:
            fail(f"expected 1 matching law entry for {name!r}, found {len(matches)}")
        entry = matches[0]
        if not is_positive_int(entry.get("inputs")):
            fail(
                f"law {name!r} reported inputs={entry.get('inputs')!r} (expected > 0)"
                f"{format_extra(entry)}"
            )
        if not is_positive_int(entry.get("accepted")):
            fail(
                f"law {name!r} reported accepted={entry.get('accepted')!r} (expected > 0)"
                f"{format_extra(entry)}"
            )


if __name__ == "__main__":
    main()
PY
}

# Fast (<1s) regression suite for the discovery scanner and JSON verdict helper.
run_helper_self_test() {
  local discover_script=$1 verdict_script=$2
  python3 - "$discover_script" "$verdict_script" <<'PY'
import json
import os
import subprocess
import sys
import tempfile


def run_discover(discover_script: str, tmpdir: str, label: str, content: str) -> subprocess.CompletedProcess[str]:
    source_path = os.path.join(tmpdir, f"{label}.clvr")
    files_nul = os.path.join(tmpdir, f"{label}.files.nul")
    cases_json = os.path.join(tmpdir, f"{label}.cases.json")
    cases_nul = os.path.join(tmpdir, f"{label}.cases.nul")
    summary_txt = os.path.join(tmpdir, f"{label}.summary.txt")
    with open(source_path, "w", encoding="utf-8") as fh:
        fh.write(content)
    with open(files_nul, "wb") as fh:
        fh.write(source_path.encode("utf-8") + b"\0")
    return subprocess.run(
        [sys.executable, discover_script, files_nul, cases_json, cases_nul, summary_txt],
        capture_output=True,
        text=True,
        check=False,
    )


def load_cases(tmpdir: str, label: str) -> list[tuple[str, str, bool]]:
    with open(os.path.join(tmpdir, f"{label}.cases.json"), "r", encoding="utf-8") as fh:
        raw = json.load(fh)
    return [(item["kind"], item["name"], bool(item["has_params"])) for item in raw]


def run_verdict(verdict_script: str, tmpdir: str, label: str, kind: str, name: str, payload: str) -> subprocess.CompletedProcess[str]:
    json_path = os.path.join(tmpdir, f"{label}.json")
    with open(json_path, "w", encoding="utf-8") as fh:
        fh.write(payload)
    return subprocess.run(
        [sys.executable, verdict_script, kind, name, json_path],
        capture_output=True,
        text=True,
        check=False,
    )


def main() -> None:
    discover_script, verdict_script = sys.argv[1:3]
    with tempfile.TemporaryDirectory(prefix="clever-hot-reload-selftest.") as tmpdir:
        # Fixture A: multiline comment before test + semicolon-separated law on same line.
        fixture_a = (
            'test "visible" (value: U8) { check(value == value) }\n'
            '/* multiline\n'
            '*/ test "hidden" { check(false) }\n'
            'test "another" { check(true) }; law hiddenLaw: false\n'
        )
        res = run_discover(discover_script, tmpdir, "fixture_a", fixture_a)
        assert res.returncode == 0, f"fixture_a failed: {res.stderr}"
        assert load_cases(tmpdir, "fixture_a") == [
            ("test", "visible", True),
            ("test", "hidden", False),
            ("test", "another", False),
            ("law", "hiddenLaw", False),
        ], f"fixture_a mismatch: {load_cases(tmpdir, 'fixture_a')}"

        # Fixture B: visibility modifiers (private, internal, transparent, combined, after ';').
        fixture_b = (
            "package review\n"
            "\n"
            'test "visible" { check(true) }\n'
            "private law privateLaw: false\n"
            "internal law internalLaw: false\n"
            "transparent law transparentLaw(value: U8): value == value\n"
            "private transparent law combinedLaw: true\n"
            'private test "privateTest" { check(false) }\n'
            'internal test "internalTest" { check(false) }\n'
            'test "semiA" { check(true) }; private test "semiPrivate" { check(true) }; internal law semiInternal: true\n'
        )
        res = run_discover(discover_script, tmpdir, "fixture_b", fixture_b)
        assert res.returncode == 0, f"fixture_b failed: {res.stderr}"
        assert load_cases(tmpdir, "fixture_b") == [
            ("test", "visible", False),
            ("law", "privateLaw", False),
            ("law", "internalLaw", False),
            ("law", "transparentLaw", True),
            ("law", "combinedLaw", False),
            ("test", "privateTest", False),
            ("test", "internalTest", False),
            ("test", "semiA", False),
            ("test", "semiPrivate", False),
            ("law", "semiInternal", False),
        ], f"fixture_b mismatch: {load_cases(tmpdir, 'fixture_b')}"

        # Fixture C: malformed top-level test/law declarations MUST fail closed.
        malformed_cases = {
            "indented_bad_test": 'test "visible" { check(true) }\n  test bad { check(true) }\n',
            "private_bad_test": 'private test bad { check(true) }\n',
            "semi_bad_test": 'test "ok" { check(true) }; test bad { check(true) }\n',
            "interp_test_name": 'test "bad $value" { check(true) }\n',
            "nul_test_name": 'test "bad\\0name" { check(true) }\n',
            "missing_brace": 'test "no_brace" (value: U8)\n',
            "bad_law_name": "law 123: true\n",
            "law_missing_colon": "law missingColon\n",
            "conflicting_mods": "private internal law conflict: true\n",
            "duplicate_test": 'test "dup" { check(true) }\ntest "dup" { check(true) }\n',
            "unmatched_brace": 'test "ok" { check(true) } }\n',
        }
        for label, body in malformed_cases.items():
            res = run_discover(discover_script, tmpdir, label, body)
            assert res.returncode != 0, f"expected failure for {label}, got exit 0"

        # Fixture D: valid uses of `test` in package/imports/fields/params/locals/strings/proofs
        # must NOT false-positive.
        fixture_d = (
            "package foo.test\n"
            "import bar.test.helper\n"
            "import baz.{\n"
            "  test,\n"
            "  other as testAlias\n"
            "}\n"
            "public import qux.test.*\n"
            "\n"
            "data Holder(val test: Bool)\n"
            "\n"
            "fun test(value: U64): U64 = value\n"
            "fun readField(holder: &Holder): Bool = holder.test\n"
            "fun multilineExpr(test: Bool): Bool =\n"
            "  test\n"
            "fun multilineLogic(flag: Bool, test: Bool): Bool =\n"
            "  flag &&\n"
            "  test\n"
            "fun localVar(): Bool {\n"
            "  val test = true\n"
            '  val raw = "test \\"not a test\\" { } law notALaw: true"\n'
            '  val nulStr = "\\0"\n'
            '  val rawBytes = b"test \\"nope\\" \\x00 \\xff"\n'
            '  /* nested /* test "nope" { } law nope: false */ comment */\n'
            "  test\n"
            "}\n"
            "\n"
            "law checkParam(test: Bool):\n"
            "  test\n"
            "  proof by lean:\n"
            '    -- test "in proof" { check(false) }\n'
            "    -- law inProof: false\n"
            "    intro test\n"
            "    sorry\n"
            "\n"
            'test "real test \\"quoted\\"" (value: U8)\n'
            "{\n"
            "  check(value == value)\n"
            "}\n"
        )
        res = run_discover(discover_script, tmpdir, "fixture_d", fixture_d)
        assert res.returncode == 0, f"fixture_d failed: {res.stderr}"
        assert load_cases(tmpdir, "fixture_d") == [
            ("law", "checkParam", True),
            ("test", 'real test "quoted"', True),
        ], f"fixture_d mismatch: {load_cases(tmpdir, 'fixture_d')}"

        # JSON verdict helper checks.
        ok_test = json.dumps(
            {
                "tests": [{"test": "visible", "status": "ok", "inputs": 1}],
                "proven": [],
                "laws": [],
            }
        )
        assert run_verdict(verdict_script, tmpdir, "v_ok_test", "test", "visible", ok_test).returncode == 0

        ok_law = json.dumps(
            {
                "tests": [],
                "proven": [],
                "laws": [{"name": "myLaw", "kind": "law", "status": "ok", "inputs": 50, "accepted": 50}],
            }
        )
        assert run_verdict(verdict_script, tmpdir, "v_ok_law", "law", "myLaw", ok_law).returncode == 0

        untested_law = json.dumps(
            {
                "tests": [],
                "proven": [],
                "laws": [{"name": "myLaw", "kind": "law", "status": "untested", "inputs": 0, "accepted": 0}],
            }
        )
        assert run_verdict(verdict_script, tmpdir, "v_untested", "law", "myLaw", untested_law).returncode != 0

        skipped_proven = json.dumps(
            {
                "tests": [],
                "proven": ["myLaw"],
                "laws": [],
            }
        )
        assert run_verdict(verdict_script, tmpdir, "v_proven", "law", "myLaw", skipped_proven).returncode != 0


if __name__ == "__main__":
    main()
PY
}

# ---- steps ---------------------------------------------------------------------------------

step_prereqs() {
  local missing=0
  local clever_version clever_on_path rustc_version cargo_version clippy_version
  local cc_version python_version script_path
  need() {
    if ! command -v "$1" >/dev/null 2>&1; then
      echo "  missing: $1 ($2)" >&2
      missing=1
    fi
  }
  need timeout "GNU coreutils"
  need cargo "Rust toolchain"
  need rustc "Rust toolchain"
  need cc "C compiler for clever c --exe"
  need python3 "Python 3 for test discovery and JSON verdict verification"
  [ "$missing" -eq 0 ] || die "missing prerequisites"

  clever_version=$(probe_version "clever" "$CLEVER" --version) || exit 1
  clever_on_path=$(type -P clever) || die "bare \`clever\` not found on PATH"
  note "clever: $CLEVER ($clever_version); bare \`clever\` on PATH: $clever_on_path"

  rustc_version=$(probe_version "rustc" rustc --version) || exit 1
  cargo_version=$(probe_version "cargo" cargo --version) || exit 1
  clippy_version=$(probe_version "cargo clippy" cargo clippy --version) \
    || die "cargo clippy is not available (rustup component add clippy)"
  note "$rustc_version; $cargo_version; $clippy_version"

  cc_version=$(probe_version "cc" cc --version) || exit 1
  note "cc: $cc_version"

  python_version=$(probe_version "python3" python3 --version) || exit 1
  note "python3: $python_version"

  if script_path=$(command -v script 2>/dev/null); then
    note "script: $script_path (PTY e2e test enabled)"
  else
    note "script not installed: PTY direct-mode test in tests/e2e.sh will skip"
  fi
}

step_fmt() {
  local timeout_seconds files_list count
  timeout_seconds=$(step_timeout fmt 300)
  files_list="$log_dir/fmt-files.nul"
  collect_files "$files_list" clvr .
  count=$(tr -cd '\0' <"$files_list" | wc -c)
  [ "$count" -gt 0 ] || die "no .clvr files found"
  note "clever fmt --check on $count files"
  xargs -0 timeout --kill-after=30 "$timeout_seconds" "$CLEVER" fmt --check <"$files_list"
}

step_check() {
  local timeout_seconds files_list count check_logs failures
  timeout_seconds=$(step_timeout check 300)
  files_list="$log_dir/check-files.nul"
  collect_files "$files_list" clvr "${CHECK_ROOTS[@]}"
  count=$(tr -cd '\0' <"$files_list" | wc -c)
  [ "$count" -gt 0 ] || die "no .clvr files found under ${CHECK_ROOTS[*]}"
  note "clever check on $count files under ${CHECK_ROOTS[*]} (jobs=$jobs, timeout=${timeout_seconds}s each)"
  check_logs="$log_dir/check"
  rm -rf -- "${check_logs:?}"
  mkdir -p -- "$check_logs"
  # shellcheck disable=SC2016
  CHECK_LOGS=$check_logs CHECK_TIMEOUT=$timeout_seconds \
    xargs -0 -n 1 -P "$jobs" bash -c '
      log="$CHECK_LOGS/$(printf "%s" "$1" | tr "/" "_").log"
      if timeout --kill-after=30 "$CHECK_TIMEOUT" "$CLEVER" check "$1" >"$log" 2>&1; then
        exit 0
      else
        status=$?
        touch "$log.failed"
        { echo "FAIL (exit $status): clever check $1"; sed "s/^/    /" "$log"; } >&2
        exit 1
      fi' _ <"$files_list" \
    || {
      failures=$(find "$check_logs" -name '*.failed' | wc -l)
      die "clever check failed ($failures of $count files; logs in $check_logs)"
    }
  note "clever check: $count files ok"
}

step_clippy() {
  local timeout_seconds lock_flag
  timeout_seconds=$(step_timeout clippy 600)
  lock_flag=$(cargo_lock_flags)
  # shellcheck disable=SC2086
  timeout --kill-after=30 "$timeout_seconds" cargo clippy $lock_flag \
    --manifest-path "$WORKSPACE_MANIFEST" --workspace --all-targets -- -D warnings
}

step_native() {
  local timeout_seconds lock_flag
  timeout_seconds=$(step_timeout native 600)
  lock_flag=$(cargo_lock_flags)
  # shellcheck disable=SC2086
  timeout --kill-after=30 "$timeout_seconds" cargo test $lock_flag \
    --manifest-path "$WORKSPACE_MANIFEST" --workspace
}

step_tests() {
  local timeout_seconds files_list test_logs cases_json cases_nul summary_file
  local discover_script verdict_script case_count test_count law_count failures
  command -v python3 >/dev/null 2>&1 \
    || die "python3 is required for test discovery and JSON verdict verification"
  timeout_seconds=$(step_timeout tests 180)
  files_list="$log_dir/test-files.nul"
  test_logs="$log_dir/tests"
  cases_json="$log_dir/test-cases.json"
  cases_nul="$log_dir/test-cases.nul"
  summary_file="$log_dir/test-summary.txt"
  discover_script="$log_dir/discover-tests.py"
  verdict_script="$log_dir/verify-test-json.py"

  rm -rf -- "${test_logs:?}"
  mkdir -p -- "$test_logs"

  collect_files "$files_list" clvr "${TEST_ROOTS[@]}"
  write_test_helpers "$discover_script" "$verdict_script"
  run_helper_self_test "$discover_script" "$verdict_script" \
    || die "test discovery/verdict helper self-test failed"

  # Discover every top-level `test "..." [(params)] { ... }` block and `law <name>[(params)]:`
  # declaration under src/ so we run targeted `--law --json --all` invocations (never unrestricted
  # `clever test <file>`, which runs heavy transitive prelude/derived property laws).
  python3 "$discover_script" "$files_list" "$cases_json" "$cases_nul" "$summary_file" \
    || die "test/law discovery failed"

  read -r case_count test_count law_count <"$summary_file"
  [ "$case_count" -gt 0 ] || die "no test blocks or laws discovered under ${TEST_ROOTS[*]}"
  note "running $test_count test blocks and $law_count laws (--n $law_samples, --json --all) across ${TEST_ROOTS[*]} (jobs=$jobs, timeout=${timeout_seconds}s each)"

  # Stream NUL-separated 5-tuples (idx, kind, has_params, file, name) to xargs -0 -n 5 -P "$jobs".
  # shellcheck disable=SC2016
  TEST_LOGS=$test_logs TEST_TIMEOUT=$timeout_seconds LAW_SAMPLES=$law_samples VERDICT_SCRIPT=$verdict_script \
    xargs -0 -n 5 -P "$jobs" bash -c '
      idx=$1 kind=$2 has_params=$3 file=$4 name=$5
      slug=$(printf "%04d_%s" "$idx" "$(printf "%s" "$name" | tr -cs "A-Za-z0-9._-" "_" | cut -c1-80)")
      json_log="$TEST_LOGS/$slug.json"
      err_log="$TEST_LOGS/$slug.stderr"
      verdict_log="$TEST_LOGS/$slug.verdict"
      if [ "$kind" = "law" ] || [ "$has_params" = "1" ]; then
        set -- "$CLEVER" test "$file" --law "$name" --n "$LAW_SAMPLES" --json --all
      else
        set -- "$CLEVER" test "$file" --law "$name" --json --all
      fi
      if timeout --kill-after=30 "$TEST_TIMEOUT" "$@" >"$json_log" 2>"$err_log"; then
        :
      else
        status=$?
        touch "$TEST_LOGS/$slug.failed"
        {
          echo "FAIL (exit $status): $*"
          if [ -s "$err_log" ]; then sed "s/^/    [stderr] /" "$err_log"; fi
          if [ -s "$json_log" ]; then sed "s/^/    [stdout] /" "$json_log"; fi
        } >&2
        exit 1
      fi
      if ! python3 "$VERDICT_SCRIPT" "$kind" "$name" "$json_log" >"$verdict_log" 2>&1; then
        touch "$TEST_LOGS/$slug.failed"
        {
          echo "FAIL (verdict): $*"
          sed "s/^/    /" "$verdict_log"
          if [ -s "$err_log" ]; then sed "s/^/    [stderr] /" "$err_log"; fi
          if [ -s "$json_log" ]; then sed "s/^/    [stdout] /" "$json_log"; fi
        } >&2
        exit 1
      fi' _ <"$cases_nul" \
    || {
      failures=$(find "$test_logs" -name '*.failed' | wc -l)
      die "clever tests failed ($failures of $case_count cases; logs in $test_logs)"
    }
  note "clever tests: $test_count test blocks + $law_count laws ok (all JSON verdicts verified)"
}

step_e2e() {
  local timeout_seconds
  timeout_seconds=$(step_timeout e2e 900)
  timeout --kill-after=30 "$timeout_seconds" ./tests/e2e.sh
}

step_prove() {
  local timeout_seconds
  timeout_seconds=$(step_timeout prove 600)
  timeout --kill-after=30 "$timeout_seconds" "$CLEVER" prove src/protocol/protocol.clvr \
    -o "$log_dir/protocol.proofs.json"
}

# ---- driver --------------------------------------------------------------------------------

if [ "${1:-}" = "--list" ]; then
  echo "core: ${CORE_STEPS[*]}"
  echo "opt-in: ${OPT_IN_STEPS[*]}"
  exit 0
fi

if [ "${1:-}" = "--self-test" ]; then
  command -v python3 >/dev/null 2>&1 \
    || die "python3 is required for --self-test"
  self_test_dir=$(mktemp -d "${TMPDIR:-/tmp}/clever-hot-reload-selftest.XXXXXX") \
    || die "cannot create temporary directory for --self-test"
  trap 'rm -rf -- "$self_test_dir"' EXIT
  write_test_helpers "$self_test_dir/discover-tests.py" "$self_test_dir/verify-test-json.py"
  run_helper_self_test "$self_test_dir/discover-tests.py" "$self_test_dir/verify-test-json.py"
  note "self-test ok (discovery + JSON verdict regression fixtures passed)"
  exit 0
fi

steps=("$@")
if [ "${#steps[@]}" -eq 0 ]; then steps=("${CORE_STEPS[@]}"); fi
needs_clever=0
for step in "${steps[@]}"; do
  case " ${CORE_STEPS[*]} ${OPT_IN_STEPS[*]} " in
    *" $step "*) ;;
    *) die "unknown step '$step' (scripts/verify.sh --list)" ;;
  esac
  if [ "$step" != clippy ] && [ "$step" != native ]; then needs_clever=1; fi
done

for variable in CLEVER_TOOLCHAIN CLEVER_TOOLCHAIN_VERSION CLEVER_STD; do
  if [ -n "${!variable+set}" ]; then
    note "ignoring $variable=${!variable} (the pin in clever-toolchain applies)"
    unset "$variable"
  fi
done

keep_logs=1
if [ -n "${HOT_RELOAD_VERIFY_LOG_DIR:-}" ]; then
  log_parent=$(cd -- "$caller_dir" && mkdir -p -- "$HOT_RELOAD_VERIFY_LOG_DIR" && cd -- "$HOT_RELOAD_VERIFY_LOG_DIR" && pwd -P) \
    || die "cannot create HOT_RELOAD_VERIFY_LOG_DIR '$HOT_RELOAD_VERIFY_LOG_DIR'"
  log_dir=$(mktemp -d "$log_parent/verify-run.XXXXXX") \
    || die "cannot create a run log directory under '$log_parent'"
else
  log_dir=$(cd -- "$caller_dir" && temporary=$(mktemp -d "${TMPDIR:-/tmp}/clever-hot-reload-verify.XXXXXX") && cd -- "$temporary" && pwd -P) \
    || die "cannot create a temporary log directory under '${TMPDIR:-/tmp}'"
  keep_logs=0
fi

if [ "$needs_clever" = 1 ]; then
  CLEVER=$(resolve_clever) || die "no usable clever (install with scripts/install-clever.sh or set CLEVER)"
  mkdir -p -- "$log_dir/bin"
  ln -sfn -- "$CLEVER" "$log_dir/bin/clever"
  PATH="$log_dir/bin:$PATH"
  export CLEVER PATH
  note "clever: $CLEVER (also \`clever\` on PATH via $log_dir/bin)"
fi

note "steps: ${steps[*]}; logs in $log_dir"
for step in "${steps[@]}"; do
  echo
  echo "==> $step"
  started=$(date +%s)
  set +e
  ( set -e; "step_$step" )
  status=$?
  set -e
  if [ "$status" -ne 0 ]; then
    echo "verify: step '$step' FAILED (exit $status) after $(( $(date +%s) - started ))s (logs in $log_dir)" >&2
    exit 1
  fi
  echo "<== $step ok ($(( $(date +%s) - started ))s)"
done

echo
if [ "$keep_logs" -eq 0 ]; then
  note "all steps passed: ${steps[*]}"
  rm -rf -- "$log_dir"
else
  note "all steps passed: ${steps[*]} (logs preserved in $log_dir)"
fi
