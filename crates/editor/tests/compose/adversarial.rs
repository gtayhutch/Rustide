use super::input;

/// A bad suffix must reject the whole snapshot, even after valid declarations.
/// Errors point into the original input without copying private data into logs.
#[track_caller]
fn reject(prefix: &str, suffixes: &[&str]) {
    for (case, suffix) in suffixes.iter().enumerate() {
        let text = format!("{prefix}{suffix}");
        let source = input(&text);
        let Err(error) = source.analyze() else {
            panic!("accepted unsupported case {case}");
        };
        let evidence = error.evidence();
        assert!(evidence.resolve(&source).is_some(), "case {case}");
        assert!(evidence.resolve(&input(&text)).is_none(), "case {case}");
        assert!(!format!("{error} {error:?}").contains("PRIVATE_VALUE"));
    }
}

const SERVICE: &str = "services:\n  worker:\n    image: local\n";
const DEPENDS: &str = "services:\n  worker:\n    depends_on:\n";
const HEALTH: &str = "services:\n  db:\n    healthcheck:\n";

#[test]
fn refuse_indirect_sources_and_multiline_text_that_looks_like_structure() {
    reject(
        SERVICE,
        &[
            "include: private.yaml",
            "    extends: other",
            "    depends_on: *references",
            "    depends_on: &references\n      - db",
            "    <<: *defaults",
            "    depends_on: !override [db]",
            "    depends_on:\n      - $PRIVATE_VALUE",
            "    depends_on:\n      db:\n        condition: ${PRIVATE_VALUE:-service_started}",
            "    command: |-\n      depends_on:\n        - fake",
            "    command: >\n      healthcheck:\n        test: fake",
            "    command: \"run\n    depends_on:\n      - fake\"",
            "---\nservices:\n  injected:\n    image: other",
        ],
    );
}

#[test]
fn reject_duplicate_declarations_even_with_alternate_spelling() {
    reject(
        SERVICE,
        &[
            "'services':\n  second:\n    image: other",
            "  \"worker\":\n    image: other",
            "    depends_on: [db]\n    'depends_on': [other]",
        ],
    );
    reject(
        DEPENDS,
        &[
            "      - db\n      - 'db'",
            "      db:\n        condition: service_started\n      'db':\n        condition: service_healthy",
            "      db:\n        condition: service_started\n        'condition': service_healthy",
        ],
    );
    reject(HEALTH, &["      test: ready\n      \"test\": [NONE]"]);
}

#[test]
fn reject_bad_boundaries_and_ambiguous_conditions() {
    reject(
        DEPENDS,
        &[
            "\t- db",
            "      - db\n       - cache",
            "      - db\n      cache:\n        condition: service_started",
            "      db:\n        condition: service_healthy\n      - cache",
            "      db:\n      condition: service_started",
            "      db:\n        required: false",
            "      db:\n        condition: service_started#PRIVATE_VALUE",
            "      db:\n        condition: PRIVATE_VALUE",
            "      db:\n        condition: service_started\n        restart: sometimes",
            "      db:\n        condition: service_healthy\n        required: [true]",
        ],
    );
    reject(
        SERVICE,
        &[
            "    depends_on: [db,,cache]",
            "    depends_on: [db, cache",
            "    depends_on: [db] trailing",
            "    depends_on: [\"db', cache]",
        ],
    );
}

#[test]
fn a_malformed_health_test_is_never_evidence() {
    reject(
        HEALTH,
        &[
            "      test: [CMD]",
            "      test: [CMD-SHELL, '']",
            "      test: [NONE, ping]",
            "      test: [INVALID, PRIVATE_VALUE]",
            "      test: [CMD, \"PRIVATE_VALUE]",
            "      test: [CMD, ping] tail",
            "      test:\n        - CMD\n        - ping\n        disable: true",
            "      test:\n        - NONE\n        - extra",
            "      disable: sometimes",
        ],
    );
}

#[test]
fn valid_health_forms_and_unresolved_targets_do_not_stop_extraction() {
    for tail in [
        "test: ping",
        "test: [CMD, ping]",
        "test: [CMD-SHELL, ping]",
        "test: [NONE]",
        "test:\n        - CMD\n        - ping",
        "disable: true",
    ] {
        let text = format!(
            "{HEALTH}      {tail}\n  worker:\n    depends_on:\n      db:\n        condition: service_healthy\n      absent:\n        condition: service_started\n        required: false\n        restart: true"
        );
        let source = input(&text);
        let facts = source.analyze().unwrap();
        assert_eq!(facts.services().len(), 2);
        assert_eq!(facts.dependencies().len(), 2);
    }
}
