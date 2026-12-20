#![forbid(unsafe_code)]

#[path = "compose/adversarial.rs"]
mod adversarial;
#[cfg(feature = "local-files")]
#[path = "compose/session.rs"]
mod session;
#[cfg(feature = "local-files")]
mod support;

use rustide_editor::Document;
use rustide_editor::compose::{Condition, HealthCheck, Input, Issue};
use std::path::Path;

const FILE: &str = "infra/compose.yaml";
const SAMPLE: &str = concat!(
    "\u{feff}# café 🧭\r\n",
    "services:\r\n  worker:\r\n    depends_on:\r\n      db:\r\n",
    "        condition: service_healthy # startup only\r\n",
    "  db:\r\n    image: postgres:18\r\n    healthcheck:\r\n",
    "      test: [\"CMD-SHELL\", \"pg_isready -U $$USER\"]\r\n      retries: 5",
);

fn input(text: &str) -> Input {
    Input::new(FILE, &Document::new(text).snapshot()).unwrap()
}

#[test]
fn a_forward_reference_links_the_condition_and_the_test_to_exact_source_bytes() {
    let src = input(SAMPLE);
    let facts = src.analyze().unwrap();
    assert_eq!(facts.services().len(), 2);
    assert_eq!(facts.dependencies().len(), 1);
    assert!(facts.diagnostics().is_empty());
    let db = facts.service("db").unwrap();
    let HealthCheck::Test(check) = db.healthcheck() else {
        panic!()
    };
    assert_eq!(
        check.resolve(&src),
        Some("[\"CMD-SHELL\", \"pg_isready -U $$USER\"]")
    );
    assert_eq!(db.declaration().resolve(&src), Some("db"));
    let edge = &facts.dependencies()[0];
    assert_eq!(edge.depends_on_source().resolve(&src), Some("depends_on"));
    assert_eq!((edge.dependent(), edge.target()), ("worker", "db"));
    assert_eq!(edge.target_source().resolve(&src), Some("db"));
    assert_ne!(edge.target_source().range(), db.declaration().range());
    assert_eq!(edge.condition(), Condition::ServiceHealthy);
    let evidence = edge.condition_source().unwrap();
    assert_eq!(evidence.resolve(&src), Some("service_healthy"));
    assert_eq!(evidence.line(), 6);
    assert_eq!(evidence.byte_column(), 20);
    assert_eq!(evidence.source().path(), Path::new(FILE));
    assert_eq!(evidence.source().revision(), 0);
    assert_eq!(evidence.source().document(), src.source().document());
    assert_eq!(
        evidence.range().start,
        SAMPLE.find("service_healthy").unwrap()
    );
    assert_eq!(
        edge.declaration().resolve(&src),
        Some("db:\r\n        condition: service_healthy")
    );
    assert!(evidence.resolve(&input(SAMPLE)).is_none());
}

#[test]
fn healthy_requires_local_check_evidence() {
    let src = input(
        "services:\n  web:\n    depends_on:\n      db:\n        condition: service_healthy\n  db:\n    image: postgres",
    );
    let facts = src.analyze().unwrap();
    assert_eq!(facts.diagnostics().len(), 1);
    let diagnostic = &facts.diagnostics()[0];
    assert_eq!(diagnostic.issue(), Issue::MissingHealthCheck);
    assert_eq!(diagnostic.evidence().resolve(&src), Some("service_healthy"));
    assert_eq!(diagnostic.related().unwrap().resolve(&src), Some("db"));
}

#[test]
fn typed_scalars_cannot_impersonate_a_name_or_check() {
    let valid = input("services:\n  0backend:\n    healthcheck:\n      test: [CMD, probe, --null]");
    assert!(valid.analyze().is_ok());
    for scalar in [
        "~", "null", "True", "FALSE", "123", "0xFF", ".nan", "-9.3e-2", "+0o7", ",ping",
    ] {
        for field in [
            format!("healthcheck:\n      test: {scalar}"),
            format!("healthcheck:\n      test: [CMD, {scalar}]"),
            format!("healthcheck:\n      test:\n        - CMD-SHELL\n        - {scalar}"),
            format!("depends_on:\n      - {scalar}"),
        ] {
            let src = input(&format!("services:\n  worker:\n    {field}"));
            assert!(src.analyze().is_err());
        }
    }
    let src = input(
        "services:\n  worker:\n    depends_on: ['null']\n  'null':\n    healthcheck:\n      test: [CMD, \"true\"]",
    );
    let facts = src.analyze().unwrap();
    assert!(facts.diagnostics().is_empty());
    assert!(matches!(
        facts.service("null").unwrap().healthcheck(),
        HealthCheck::Test(_)
    ));
}

#[test]
fn a_condition_is_a_property_and_clicking_stale_evidence_cannot_retarget_a_new_revision() {
    let mut doc = Document::new(SAMPLE);
    let src = Input::new(FILE, &doc.snapshot()).unwrap();
    let facts = src.analyze().unwrap();
    let old = &facts.dependencies()[0];
    let condition = old.condition_source().unwrap();
    let moved = Input::new("moved.yaml", &doc.snapshot()).unwrap();
    assert!(condition.resolve(&moved).is_none());
    assert!(old.key() != moved.analyze().unwrap().dependencies()[0].key());
    doc.replace(condition.range(), "service_started").unwrap();
    let next = Input::new(FILE, &doc.snapshot()).unwrap();
    let current = next.analyze().unwrap();
    let new = &current.dependencies()[0];
    assert!(new.key() == old.key());
    assert_eq!(new.key().project, Path::new(FILE));
    assert_eq!(new.condition(), Condition::ServiceStarted);
    assert_eq!(
        new.condition_source().unwrap().resolve(&next),
        Some("service_started")
    );
    assert_eq!(current.source().revision(), 1);
    assert_eq!(
        current.source().extractor_version(),
        rustide_editor::compose::EXTRACTOR_VERSION
    );
    assert!(condition.resolve(&next).is_none());
    assert_eq!(doc.undo_depth(), 1);
    assert!(doc.undo().unwrap());
    assert_eq!(doc.text(), SAMPLE);
    assert!(
        condition
            .resolve(&Input::new(FILE, &doc.snapshot()).unwrap())
            .is_none()
    );
    assert_eq!(condition.resolve(&src), Some("service_healthy"));
    assert!(!doc.is_dirty());
}

#[test]
fn lists_and_long_conditions_describe_only_explicit_edges() {
    let src = input(concat!(
        "services:\r",
        "  web:\r",
        "    depends_on: ['db', cache]\r",
        "    environment:\r",
        "      depends_on: false-target\r",
        "      PASSWORD: 'fake#key: value'\r",
        "    ports: [\"8080:8080\"]\r",
        "    links:\r      - ignored\r",
        "    command: 'echo depends_on: fake'\r",
        "  cache:\r    depends_on:\r      - \"db\" # comment\r",
        "  worker:\r    depends_on:\r      db:\r",
        "        condition: 'service_completed_successfully'\r",
        "        required: false\r        restart: true\r",
        "      missing:\r        condition: service_started\r",
        "  db: {}",
    ));
    let facts = src.analyze().unwrap();
    assert_eq!(
        facts
            .services()
            .iter()
            .map(|s| s.name())
            .collect::<Vec<_>>(),
        ["web", "cache", "worker", "db"]
    );
    assert_eq!(facts.dependencies().len(), 5);
    for edge in &facts.dependencies()[..3] {
        assert_eq!(edge.condition(), Condition::ServiceStarted);
        assert!(edge.condition_source().is_none());
        assert_eq!(edge.target_source().resolve(&src), Some(edge.target()));
    }
    let completed = &facts.dependencies()[3];
    assert_eq!(
        completed.condition(),
        Condition::ServiceCompletedSuccessfully
    );
    assert_eq!(
        completed.condition_source().unwrap().resolve(&src),
        Some("service_completed_successfully")
    );
    let (v, at) = completed.required().unwrap();
    assert!(!v && at.resolve(&src) == Some("false"));
    let (v, at) = completed.restart().unwrap();
    assert!(v && at.resolve(&src) == Some("true"));
    assert_eq!(facts.diagnostics().len(), 1);
    let warning = &facts.diagnostics()[0];
    assert_eq!(warning.issue(), Issue::MissingService);
    assert_eq!(warning.dependency_index(), 4);
    assert_eq!(warning.evidence().resolve(&src), Some("missing"));
    assert!(warning.related().is_none());
}

#[test]
fn the_check_must_belong_to_the_target_and_disabled_is_distinct_from_unresolved() {
    for (setting, expected) in [
        ("test: NONE", None),
        ("test: 'curl -f http://localhost:80/#ready'", None),
        ("test:\n        - CMD\n        - ping", None),
        ("disable: true", Some(Issue::DisabledHealthCheck)),
        ("test: ['NONE']", Some(Issue::DisabledHealthCheck)),
        ("interval: 5s", Some(Issue::MissingHealthCheck)),
    ] {
        let src = input(&format!(
            "services:\n  worker:\n    healthcheck:\n      test: ready\n    depends_on:\n      db:\n        condition: service_healthy\n  db:\n    healthcheck:\n      {setting}"
        ));
        let facts = src.analyze().unwrap();
        assert_eq!(facts.diagnostics().first().map(|d| d.issue()), expected);
        if expected == Some(Issue::DisabledHealthCheck) {
            let HealthCheck::Disabled(at) = facts.service("db").unwrap().healthcheck() else {
                panic!()
            };
            let detail = facts.diagnostics()[0].related().unwrap();
            assert_eq!(detail.range(), at.range());
            assert_eq!(
                detail.resolve(&src),
                Some(setting.trim_start_matches("test: "))
            );
        }
    }
}

#[test]
fn file_and_output_limits_are_inclusive_and_never_return_a_prefix() {
    use rustide_editor::compose::{
        ErrorKind, MAX_BYTES, MAX_DEPENDENCIES, MAX_LINE_BYTES, MAX_LINES, MAX_LIST_ITEMS,
        MAX_NAME_BYTES, MAX_SERVICES,
    };
    let limit = |text: &str| {
        let src = input(text);
        let Err(error) = src.analyze() else {
            panic!("oversized input yielded facts")
        };
        assert_eq!(error.kind(), ErrorKind::Limit);
        assert!(error.evidence().resolve(&src).is_some());
    };
    let mut bytes = "services: {}\n".to_owned();
    while bytes.len() + MAX_LINE_BYTES < MAX_BYTES {
        bytes.push_str(&"#".repeat(MAX_LINE_BYTES));
        bytes.push('\n');
    }
    bytes.push_str(&"#".repeat(MAX_BYTES - bytes.len()));
    assert!(input(&bytes).analyze().is_ok());
    limit(&(bytes + "#"));
    let lines = format!("{}services: {}", "\n".repeat(MAX_LINES - 1), "{}");
    assert!(input(&lines).analyze().is_ok());
    limit(&format!("\n{lines}"));
    limit(&format!("services: {{}}\n#{}", "x".repeat(MAX_LINE_BYTES)));
    let name = "x".repeat(MAX_NAME_BYTES);
    assert!(
        input(&format!("services:\n  {name}: {{}}"))
            .analyze()
            .is_ok()
    );
    limit(&format!("services:\n  {name}x: {{}}"));
    let mut services = "services:\n".to_owned();
    for n in 0..MAX_SERVICES {
        services.push_str(&format!("  s{n}: {{}}\n"));
    }
    assert_eq!(
        input(&services).analyze().unwrap().services().len(),
        MAX_SERVICES
    );
    limit(&(services + "  overflow: {}"));
    let targets = (0..MAX_LIST_ITEMS)
        .map(|i| format!("s{i}"))
        .collect::<Vec<_>>()
        .join(",");
    limit(&format!(
        "services:\n  a:\n    depends_on: [{targets},more]"
    ));
    let mut edges = "services:\n".to_owned();
    for i in 0..MAX_DEPENDENCIES / MAX_LIST_ITEMS {
        edges.push_str(&format!("  web{i}:\n    depends_on: [{targets}]\n"));
    }
    let full = input(&edges).analyze().unwrap();
    assert_eq!(full.dependencies().len(), MAX_DEPENDENCIES);
    assert_eq!(full.diagnostics().len(), MAX_DEPENDENCIES);
    limit(&(edges + "  last:\n    depends_on: [more]"));
}

#[test]
fn unrelated_private_values_never_appear_in_diagnostics_or_resolve_across_documents() {
    use rustide_editor::compose::ErrorKind;
    let doc = Document::new(
        "services:\n  db:\n    environment:\n      TOKEN: 'value # kept private'\n    extends: other",
    );
    for path in [
        "",
        ".",
        "./x",
        "x/../y",
        "x//y",
        "x/y/",
        "/file",
        "C:\\file",
        "\\\\host\\file",
        "a\0b",
    ] {
        assert!(Input::new(path, &doc.snapshot()).is_err());
    }
    let src = Input::new("private.yml", &doc.snapshot()).unwrap();
    let Err(error) = src.analyze() else { panic!() };
    assert_eq!(error.kind(), ErrorKind::Unsupported);
    assert_eq!(error.evidence().resolve(&src), Some("extends"));
    let message = format!("{error:?} {error}");
    for private in ["value", "TOKEN", "private", "extends", "other"] {
        assert!(!message.contains(private));
    }
    for bad in [
        "",
        "# comment only",
        "version: '3'",
        "services:\n",
        "services: []",
        "services:\n  db:\n    image: x\0y",
        "services:\n  db:\n    healthcheck:\n      test: [CMD, ok]\n      disable: true",
    ] {
        assert!(input(bad).analyze().is_err());
    }
}

#[test]
fn every_prefix_of_a_multibyte_snapshot_returns_only_resolvable_spans() {
    for end in SAMPLE.char_indices().map(|(i, _)| i).chain([SAMPLE.len()]) {
        let src = input(&SAMPLE[..end]);
        match src.analyze() {
            Ok(facts) => {
                for service in facts.services() {
                    assert_eq!(service.declaration().resolve(&src), Some(service.name()));
                }
                for edge in facts.dependencies() {
                    assert_eq!(edge.target_source().resolve(&src), Some(edge.target()));
                    assert!(edge.declaration().resolve(&src).is_some());
                }
            }
            Err(error) => assert!(error.evidence().resolve(&src).is_some()),
        }
    }
}

#[test]
fn a_service_id_is_scoped_to_its_file_and_name_across_revisions() {
    use rustide_editor::compose::ServiceId;
    let original = input(SAMPLE).analyze().unwrap();
    let id = original.service("worker").unwrap().id();
    assert_eq!(id, ServiceId::new(FILE, "worker").unwrap());
    let changed = input("services:\n  db: {}\n  worker: {}")
        .analyze()
        .unwrap();
    assert_eq!(changed.service_by_id(&id).unwrap().id(), id);
    assert!(
        changed
            .service_by_id(&ServiceId::new("compose.yaml", "worker").unwrap())
            .is_none()
    );
    assert!(
        changed
            .service_by_id(&ServiceId::new(FILE, "Worker").unwrap())
            .is_none()
    );
    for (path, name) in [
        ("../compose.yaml", "worker"),
        (FILE, ""),
        (FILE, "bad name"),
        ("", "db"),
    ] {
        assert!(ServiceId::new(path, name).is_err());
    }
    assert!(!format!("{id:?}").contains("worker"));
}
