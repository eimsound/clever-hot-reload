//! Single Source of Truth parity tests between Clever `.clvr` constants and `#![no_std]` Rust.

use std::collections::BTreeMap;
use std::fs;
use std::path::Path;

use crate::stdio;
use crate::sys;

/// Strip `//` line comments and nested `/* ... */` block comments from Clever source text.
fn strip_clever_comments(source: &str) -> String {
    let bytes = source.as_bytes();
    let mut output = String::with_capacity(source.len());
    let mut index = 0usize;
    let mut block_depth = 0usize;

    while index < bytes.len() {
        if block_depth > 0 {
            if index + 1 < bytes.len() && bytes[index] == b'/' && bytes[index + 1] == b'*' {
                block_depth += 1;
                index += 2;
            } else if index + 1 < bytes.len() && bytes[index] == b'*' && bytes[index + 1] == b'/' {
                block_depth -= 1;
                index += 2;
            } else {
                if bytes[index] == b'\n' {
                    output.push('\n');
                }
                index += 1;
            }
            continue;
        }

        if index + 1 < bytes.len() && bytes[index] == b'/' && bytes[index + 1] == b'/' {
            index += 2;
            while index < bytes.len() && bytes[index] != b'\n' {
                index += 1;
            }
            continue;
        }

        if index + 1 < bytes.len() && bytes[index] == b'/' && bytes[index + 1] == b'*' {
            block_depth = 1;
            index += 2;
            continue;
        }

        let character = source[index..].chars().next().unwrap();
        output.push(character);
        index += character.len_utf8();
    }

    assert_eq!(
        block_depth, 0,
        "unterminated block comment in Clever source"
    );
    output
}

fn parse_clever_u64_literal(raw_literal: &str) -> u64 {
    let trimmed = raw_literal.trim();
    let digits_with_underscores = trimmed
        .strip_suffix("u64")
        .unwrap_or_else(|| panic!("expected `u64` suffix on Clever literal `{trimmed}`"));
    let clean: String = digits_with_underscores
        .chars()
        .filter(|&character| character != '_')
        .collect();
    if let Some(hex_digits) = clean
        .strip_prefix("0x")
        .or_else(|| clean.strip_prefix("0X"))
    {
        u64::from_str_radix(hex_digits, 16)
            .unwrap_or_else(|error| panic!("invalid hex U64 literal `{trimmed}`: {error}"))
    } else if let Some(binary_digits) = clean
        .strip_prefix("0b")
        .or_else(|| clean.strip_prefix("0B"))
    {
        u64::from_str_radix(binary_digits, 2)
            .unwrap_or_else(|error| panic!("invalid binary U64 literal `{trimmed}`: {error}"))
    } else {
        clean
            .parse::<u64>()
            .unwrap_or_else(|error| panic!("invalid decimal U64 literal `{trimmed}`: {error}"))
    }
}

/// Extract every `const HR_*: U64 = <literal>` declaration from a Clever source file.
fn parse_clever_hr_u64_constants(source: &str, source_label: &str) -> BTreeMap<String, u64> {
    let stripped = strip_clever_comments(source);
    let mut constants = BTreeMap::new();

    for (line_index, raw_line) in stripped.lines().enumerate() {
        let line = raw_line.trim();
        let Some(after_const) = line
            .strip_prefix("const ")
            .or_else(|| line.strip_prefix("public const "))
            .or_else(|| line.strip_prefix("internal const "))
        else {
            continue;
        };
        let Some((declaration_head, value_expression)) = after_const.split_once('=') else {
            continue;
        };
        let Some((raw_name, raw_type)) = declaration_head.split_once(':') else {
            continue;
        };
        let name = raw_name.trim();
        let declared_type = raw_type.trim();
        if !name.starts_with("HR_") {
            continue;
        }
        assert_eq!(
            declared_type,
            "U64",
            "{source_label}:{}: expected `{name}` to have type `U64`, found `{declared_type}`",
            line_index + 1
        );
        let value = parse_clever_u64_literal(value_expression);
        let previous = constants.insert(name.to_string(), value);
        assert!(
            previous.is_none(),
            "{source_label}:{}: duplicate constant `{name}`",
            line_index + 1
        );
    }

    constants
}

#[test]
fn clever_and_rust_sentinels_and_bridge_flags_match_exactly() {
    let manifest_directory = Path::new(env!("CARGO_MANIFEST_DIR"));
    let status_path = manifest_directory.join("../src/status/status.clvr");
    let proc_path = manifest_directory.join("../src/proc/proc.clvr");

    let status_source = fs::read_to_string(&status_path)
        .unwrap_or_else(|error| panic!("failed to read {}: {error}", status_path.display()));
    let proc_source = fs::read_to_string(&proc_path)
        .unwrap_or_else(|error| panic!("failed to read {}: {error}", proc_path.display()));

    let status_constants = parse_clever_hr_u64_constants(&status_source, "src/status/status.clvr");
    let proc_constants = parse_clever_hr_u64_constants(&proc_source, "src/proc/proc.clvr");

    // 1. Verify `stdio` and `sys` expose identical `HR_ERR` and `HR_BROKEN`.
    assert_eq!(stdio::HR_ERR, sys::HR_ERR);
    assert_eq!(stdio::HR_BROKEN, sys::HR_BROKEN);

    // 2. Every status sentinel in `src/status/status.clvr` must match Rust 100%.
    let expected_status: &[(&str, u64)] = &[
        ("HR_ERR", sys::HR_ERR),
        ("HR_TIMEOUT", sys::HR_TIMEOUT),
        ("HR_BROKEN", sys::HR_BROKEN),
        ("HR_TRUNC", sys::HR_TRUNC),
        ("HR_INTR", sys::HR_INTR),
    ];
    for &(name, rust_value) in expected_status {
        let clever_value = status_constants.get(name).copied().unwrap_or_else(|| {
            panic!("missing `{name}` in src/status/status.clvr");
        });
        assert_eq!(
            clever_value, rust_value,
            "sentinel `{name}` drifted between Clever ({clever_value}) and Rust ({rust_value})"
        );
    }
    assert_eq!(
        status_constants.len(),
        expected_status.len(),
        "unexpected extra `HR_*` constant in src/status/status.clvr: {status_constants:?}"
    );

    // 3. Every bridge flag / selector / constant in `src/proc/proc.clvr` must match Rust 100%.
    let expected_proc: &[(&str, u64)] = &[
        ("HR_WAIT_FOREVER", u64::MAX),
        ("HR_SPAWN_INHERIT", sys::HR_SPAWN_INHERIT),
        ("HR_SPAWN_PIPES", sys::HR_SPAWN_PIPES),
        ("HR_SPAWN_CAPTURE_OUT", sys::HR_SPAWN_CAPTURE_OUT),
        ("HR_SPAWN_NEW_PGROUP", sys::HR_SPAWN_NEW_PGROUP),
        ("HR_PIPE_STDOUT", sys::HR_PIPE_STDOUT),
        ("HR_PIPE_STDERR", sys::HR_PIPE_STDERR),
        ("HR_POLL_STDIN", sys::HR_POLL_STDIN),
        ("HR_POLL_STDERR", sys::HR_POLL_STDERR),
        ("HR_SIG_INT", 2),
        ("HR_SIG_KILL", sys::SIGKILL_OS as u64),
        ("HR_SIG_TERM", sys::SIGTERM_OS as u64),
        ("HR_PATH_MISSING", sys::HR_PATH_MISSING),
        ("HR_PATH_FILE", sys::HR_PATH_FILE),
        ("HR_PATH_DIR", sys::HR_PATH_DIR),
    ];
    for &(name, rust_value) in expected_proc {
        let clever_value = proc_constants.get(name).copied().unwrap_or_else(|| {
            panic!("missing `{name}` in src/proc/proc.clvr");
        });
        assert_eq!(
            clever_value, rust_value,
            "bridge constant `{name}` drifted between Clever ({clever_value}) and Rust ({rust_value})"
        );
    }
    assert_eq!(
        proc_constants.len(),
        expected_proc.len(),
        "unexpected extra `HR_*` constant in src/proc/proc.clvr: {proc_constants:?}"
    );

    // 4. Verify spawn mode mask covers all stdio modes without overlapping HR_SPAWN_NEW_PGROUP.
    assert_eq!(
        sys::HR_SPAWN_INHERIT & sys::HR_SPAWN_MODE_MASK,
        sys::HR_SPAWN_INHERIT
    );
    assert_eq!(
        sys::HR_SPAWN_PIPES & sys::HR_SPAWN_MODE_MASK,
        sys::HR_SPAWN_PIPES
    );
    assert_eq!(
        sys::HR_SPAWN_CAPTURE_OUT & sys::HR_SPAWN_MODE_MASK,
        sys::HR_SPAWN_CAPTURE_OUT
    );
    assert_eq!(sys::HR_SPAWN_NEW_PGROUP & sys::HR_SPAWN_MODE_MASK, 0);
}

#[test]
fn clever_constant_parser_ignores_comments_and_handles_formatted_literals() {
    let sample = r#"
        package hot_reload
        // const HR_FAKE_LINE: U64 = 99u64
        /*
           const HR_FAKE_BLOCK: U64 = 88u64
           /* nested const HR_FAKE_NESTED: U64 = 77u64 */
        */
        const HR_DECIMAL: U64 = 1_000_000u64
        const HR_HEX: U64 = 0xff_00u64
        const NON_HR_IGNORED: U64 = 42u64
    "#;
    let parsed = parse_clever_hr_u64_constants(sample, "sample.clvr");
    assert_eq!(parsed.len(), 2);
    assert_eq!(parsed.get("HR_DECIMAL"), Some(&1_000_000));
    assert_eq!(parsed.get("HR_HEX"), Some(&0xff00));
}
