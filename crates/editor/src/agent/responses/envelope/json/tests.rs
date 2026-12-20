use super::*;

fn accepts(value: &str) -> bool {
    parse(&format!(r#"{{"field":{value}}}"#)).is_some()
}

#[test]
fn structural_limits_are_inclusive_even_for_ignored_values() {
    let nested = |n: usize| format!("{}0{}", "[".repeat(n), "]".repeat(n));
    assert!(accepts(&nested(DEPTH - 1)));
    assert!(!accepts(&nested(DEPTH)));
    assert!(!accepts(&nested(32_768)));

    let row = |n| format!("[{}]", vec!["null"; n].join(","));
    let map = |n| {
        format!(
            "{{{}}}",
            (0..n)
                .map(|i| format!("\"{i}\":false"))
                .collect::<Vec<_>>()
                .join(",")
        )
    };
    assert!(accepts(&row(WIDTH)));
    assert!(!accepts(&row(WIDTH + 1)));
    assert!(accepts(&map(WIDTH)));
    assert!(!accepts(&map(WIDTH + 1)));

    // Root + outer array + 16 inner arrays + 16 * 62 values + 14 leaves.
    let many = |n| {
        format!(
            "[{},{}]",
            vec![row(62); 16].join(","),
            vec!["1"; n].join(",")
        )
    };
    assert!(accepts(&many(14)));
    assert!(!accepts(&many(15)));
}

#[test]
fn only_one_complete_object_and_strict_json_tokens_are_valid() {
    assert!(parse(" \r\n {\"a\":[true,false,null,-0,1.2E-3,0e+00,{}]} \t").is_some());
    for data in [
        "",
        "[]",
        "null",
        "{}{}",
        "{}x",
        "{ } // comment",
        "{0:false}",
        "{\"x\":1,}",
        "\u{feff}{}",
        "{}\u{a0}",
    ] {
        assert!(parse(data).is_none());
    }
    for bad in [
        "NaN",
        "Infinity",
        "True",
        "undefined",
        "00",
        "01.0",
        "-01",
        ".5",
        "1.",
        "-",
        "+1",
        "1e",
        "1e+",
        "--2",
        "[1,]",
        "[1 2]",
        "{,}",
        "{",
        "[",
        "false true",
        "nul",
        "01e+3",
    ] {
        assert!(!accepts(bad));
    }
    assert!(accepts(&"1".repeat(NUMBER_BYTES)));
    assert!(!accepts(&"1".repeat(NUMBER_BYTES + 1)));
    let integer = |number: &str| parse(&format!("{{\"n\":{number}}}"))?.remove("n")?.uint();
    assert_eq!(integer("18446744073709551615"), Some(u64::MAX));
    for bad in ["18446744073709551616", "-0", "1e0", "0.0", "\"1\""] {
        assert_eq!(integer(bad), None);
    }
}

#[test]
fn strings_and_keys_are_bounded_after_unescaping() {
    let key = |n| format!("{{\"{}\":null}}", r#"\u00e9"#.repeat(n));
    assert!(accepts(&key(KEY_BYTES / 2)));
    assert!(!accepts(&key(KEY_BYTES / 2 + 1)));
    let value = |n| format!("\"{}\"", "🌱".repeat(n));
    assert!(accepts(&value(MAX_OUTPUT_BYTES / 4)));
    assert!(!accepts(&value(MAX_OUTPUT_BYTES / 4 + 1)));
    let full = format!("{{}}{}", " ".repeat(MAX_DATA_BYTES - 2));
    assert!(parse(&full).is_some());
    assert!(parse(&(full + " ")).is_none());

    let mut object = parse(r#"{"\u0061":"\"\\\/\b\f\n\r\t\u00E9\ud83c\udf31"}"#).unwrap();
    assert_eq!(
        object.remove("a").unwrap().text().unwrap(),
        "\"\\/\x08\x0c\n\r\té🌱"
    );
    for malformed in [
        r#""\ud800""#,
        r#""\ud800\u1234""#,
        r#""\udfff""#,
        r#""\uZZZZ""#,
        r#""\u123""#,
        r#""\u0🌱""#,
        r#""\q""#,
        r#""\u0000""#,
        "\"\n\"",
        "\"\t\"",
        "\"\\",
        "\"open",
    ] {
        assert!(!accepts(malformed));
    }
}

#[test]
fn duplicate_names_compare_unicode_scalars_within_each_object() {
    for duplicate in [
        r#"{"":1,"":2}"#,
        r#"{"id":true,"\u0069d":true}"#,
        r#"[{"🌱":0,"\uD83C\uDF31":0}]"#,
        r#"{"a":{"b":{"\/":1,"/":null}}}"#,
    ] {
        assert!(!accepts(duplicate));
    }
    assert!(accepts(r#"[{"x":0},{"x":0,"X":1}]"#));
}
