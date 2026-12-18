# Third-Party Notices

`clever-hot-reload`'s own code is licensed under the MIT License ([`LICENSE`](LICENSE)). This file
lists the provenance audit result for this repository and the third-party material compiled into
binaries built from it, under the licenses that material carries. Nothing here relicenses
third-party material under the MIT License.

This file is an inventory kept by the maintainers. It is not legal advice.

There are two ways `clever-hot-reload` is distributed, and they carry different material:

- **Source** (this repository). Section 1 applies.
- **Binaries** (`clever-hot-reload`, `libhr_proc.a`, `libhr_worker.a`, or a Worker binary built
  with `hot_reload`). These contain code compiled from toolchains outside this repository as well.
  Section 2 lists them and how to gather their notices.

## 1. Source repository provenance

All tracked files in this repository — the Clever library, CLI, and examples (`src/`, `examples/`),
the `#![no_std]` Rust POSIX staticlib bridges (`native/src/`, `native/worker/src/`), the test
suite (`tests/`), and the tooling and CI files (`scripts/`, `.github/workflows/`) — have been
audited for third-party code, ported code, and third-party data tables.

- **Original `clever-hot-reload` code:** All files under `src/`, `examples/`, `native/`, and
  `tests/` are original `clever-hot-reload` work offered under the MIT License
  ([`LICENSE`](LICENSE)).
- **Adapted third-party files:** The release-install, verification, and Linux CI automation files
  listed in Section 1.1 below are substantially adapted from **Cuju** (MIT License).
- **Checked references (not derived):**
  - **Fuju** (Apache-2.0): inspected `src/Fuju/HotReload/HotReload.cs`, which is a .NET reflection
    `MetadataUpdateHandler` for UI components and shares no code or design with `clever-hot-reload`.
  - **Go `air`**: the default watch-rebuild-restart CLI mode is named `air` as a conceptual
    reference to the watch/restart workflow; no code or configuration format is copied or ported.
  - **Standard mathematical constants**: `native/src/buf.rs` uses the public-domain SplitMix64
    mixing constants (`0x9E3779B97F4A7C15`, `0xBF58476D1CE4E5B9`, `0x94D049BB133111EB`) for its
    internal `(dev, ino)` hash set, and `tests/e2e.sh` uses Knuth's MMIX linear congruential
    generator constants in a timeout test fixture. Neither is copied third-party source code.

### 1.1 Cuju (MIT License)

The following files in this repository are substantially adapted from the **Cuju** project:

- `scripts/install-clever.sh` — adapted from Cuju's `scripts/install-clever.sh`
- `scripts/verify.sh` — adapted from Cuju's `scripts/verify.sh` and `scripts/smoke.sh`
- `.github/workflows/ci.yml` — adapted from Cuju's `.github/workflows/ci.yml`

Cuju is licensed under the MIT License. Its copyright and permission notice reads:

```text
MIT License

Copyright (c) 2026 Cuju contributors

Permission is hereby granted, free of charge, to any person obtaining a copy
of this software and associated documentation files (the "Software"), to deal
in the Software without restriction, including without limitation the rights
to use, copy, modify, merge, publish, distribute, sublicense, and/or sell
copies of the Software, and to permit persons to whom the Software is
furnished to do so, subject to the following conditions:

The above copyright notice and this permission notice shall be included in all
copies or substantial portions of the Software.

THE SOFTWARE IS PROVIDED "AS IS", WITHOUT WARRANTY OF ANY KIND, EXPRESS OR
IMPLIED, INCLUDING BUT NOT LIMITED TO THE WARRANTIES OF MERCHANTABILITY,
FITNESS FOR A PARTICULAR PURPOSE AND NONINFRINGEMENT. IN NO EVENT SHALL THE
AUTHORS OR COPYRIGHT HOLDERS BE LIABLE FOR ANY CLAIM, DAMAGES OR OTHER
LIABILITY, WHETHER IN AN ACTION OF CONTRACT, TORT OR OTHERWISE, ARISING FROM,
OUT OF OR IN CONNECTION WITH THE SOFTWARE OR THE USE OR OTHER DEALINGS IN THE
SOFTWARE.
```

## 2. Material compiled into binaries

A binary built from `clever-hot-reload` contains, besides this repository's own code, the
components below. Each keeps its own license. A binary distribution needs the notices of the
components that are actually in that binary.

### 2.1 Rust crates

`native/Cargo.toml` (`hr_proc`) and `native/worker/Cargo.toml` (`hr_worker`) have **zero** external
crates.io or git dependencies (`[dependencies]` is empty in both manifests, and no
`native/Cargo.lock` is required).

### 2.2 Rust core and standard library

Release builds of `libhr_proc.a` and `libhr_worker.a` are `#![no_std]` and link Rust's `core` (and
`compiler_builtins`); test builds (`cargo test`) also link `alloc` and `std`. The Rust libraries
are licensed under `MIT OR Apache-2.0`, with parts under their own licenses (including
`Unicode-3.0`). The complete notices are installed by the `rustc` component itself (even under
rustup's `minimal` profile, as in CI) under `$(rustc --print sysroot)/share/doc/rust/`:
specifically `share/doc/rust/COPYRIGHT-library.html` along with the license texts under
`share/doc/rust/licenses/` (including `licenses/Apache-2.0.txt`, `licenses/MIT.txt`, and
`licenses/Unicode-3.0.txt`). The corresponding source-level notice and license files (`COPYRIGHT`,
`LICENSE-APACHE`, and `LICENSE-MIT`) are also available in the upstream `rust-lang/rust` repository
for the matching toolchain version.

### 2.3 Clever standard library and runtime

Native builds (`clever c ... --exe`) compile CleverLang's standard library and runtime into the
executable (`clever-hot-reload` and any compiled Worker binary). CleverLang is licensed under
`Apache-2.0 WITH LLVM-exception`. Its `NOTICE` (CleverLang 0.3.0) states that, under the LLVM
Exceptions, the parts of the standard library or runtime that the compiler embeds in a compiled
program may be redistributed in that program without carrying CleverLang's license or notice, and
that third-party material keeps its own license. It lists one such item that a compiled program
can contain:

> `simdutf` (MIT License, Copyright 2021 The simdutf authors): the UTF-8 classification tables of
> the Keiser-Lemire lookup algorithm, used in `Clever/Prelude/text.clvr` (the standard library's
> vector UTF-8 validator). A program that compiles in this validator contains material under
> `simdutf`'s MIT license.

A binary distribution of `clever-hot-reload` or of a Worker built with CleverLang should therefore
include `simdutf`'s notice, which is in CleverLang's `bench/utf8/NOTICE` and reads:

```text
Copyright 2021 The simdutf authors

Permission is hereby granted, free of charge, to any person obtaining a copy of
this software and associated documentation files (the "Software"), to deal in
the Software without restriction, including without limitation the rights to
use, copy, modify, merge, publish, distribute, sublicense, and/or sell copies of
the Software, and to permit persons to whom the Software is furnished to do so,
subject to the following conditions:

The above copyright notice and this permission notice shall be included in all
copies or substantial portions of the Software.

THE SOFTWARE IS PROVIDED "AS IS", WITHOUT WARRANTY OF ANY KIND, EXPRESS OR
IMPLIED, INCLUDING BUT NOT LIMITED TO THE WARRANTIES OF MERCHANTABILITY,
FITNESS FOR A PARTICULAR PURPOSE AND NONINFRINGEMENT. IN NO EVENT SHALL THE
AUTHORS OR COPYRIGHT HOLDERS BE LIABLE FOR ANY CLAIM, DAMAGES OR OTHER
LIABILITY, WHETHER IN AN ACTION OF CONTRACT, TORT OR OTHERWISE, ARISING FROM,
OUT OF OR IN CONNECTION WITH THE SOFTWARE OR THE USE OR OTHER DEALINGS IN THE
SOFTWARE.
```

Check the CleverLang release you build with for its current `NOTICE`.

### 2.4 Not included

- **Operating system libraries** (such as `libc` / `libpthread` on Linux or `libSystem` on macOS)
  are linked dynamically from the target system and are not shipped by a `clever-hot-reload` build.
  A distribution that bundles system libraries takes on their licenses.
- **Build tools** (`clever`, `cargo`, `rustc`, `cc`) run on the build machine; only their output
  enters the binary, covered by sections 2.2 and 2.3.

## 3. Keeping this file current

- When adding any third-party file, ported code, or data table to this repository, record its
  upstream, revision, license, and notice in section 1, and add the license text under `LICENSES/`
  if needed.
- If external Rust crates are ever added to `native/Cargo.toml` or `native/worker/Cargo.toml`,
  commit `native/Cargo.lock`, update section 2.1, and include crate notices in binary
  distributions.
- Keep `rust-version`, `license`, and `publish` in sync between `native/Cargo.toml` and
  `native/worker/Cargo.toml`.
