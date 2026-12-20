//! Match by project and names. Compare effective settings, never line numbers.
//! Both inputs come from the same file binding in a single comparison request.
use super::{Facts, Input};
use crate::compose::{Analysis, Condition, HealthCheck, Issue, ServiceId};
use std::collections::{BTreeMap, BTreeSet};
use std::fmt::Write;

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Health {
    Unresolved,
    Disabled,
    Test,
}

#[derive(Debug, Eq, PartialEq)]
pub struct ServiceChange {
    pub service: ServiceId,
    pub before: Option<Health>,
    pub after: Option<Health>,
    /// Two defined tests have different source bytes. Keep neither command.
    pub test_changed: bool,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct DependencyValue {
    pub condition: Condition,
    pub required: bool,
    pub restart: bool,
    pub issue: Option<Issue>,
}

#[derive(Debug, Eq, PartialEq)]
pub struct DependencyChange {
    pub dependent: ServiceId,
    pub target: ServiceId,
    pub before: Option<DependencyValue>,
    pub after: Option<DependencyValue>,
}

/// A missing endpoint of a change means addition or removal. Both endpoints
/// present means properties or the diagnostic changed on the same identity.
#[derive(Debug, Eq, PartialEq)]
pub struct Changes {
    pub services: Vec<ServiceChange>,
    pub dependencies: Vec<DependencyChange>,
}

fn services<'a>(
    input: &'a Input,
    facts: &'a Analysis,
) -> BTreeMap<&'a str, (Health, Option<&'a str>)> {
    facts
        .services()
        .iter()
        .map(|service| {
            let health = match service.healthcheck() {
                HealthCheck::Unresolved => (Health::Unresolved, None),
                HealthCheck::Disabled(_) => (Health::Disabled, None),
                HealthCheck::Test(e) => (Health::Test, e.resolve(input)),
            };
            (service.name(), health)
        })
        .collect()
}

fn edges(facts: &Analysis) -> BTreeMap<(&str, &str), DependencyValue> {
    let mut issues = vec![None; facts.dependencies().len()];
    for diagnostic in facts.diagnostics() {
        issues[diagnostic.dependency_index()] = Some(diagnostic.issue());
    }
    facts
        .dependencies()
        .iter()
        .zip(issues)
        .map(|(d, issue)| {
            let value = DependencyValue {
                condition: d.condition(),
                required: d.required().is_none_or(|(value, _)| value),
                restart: d.restart().is_some_and(|(value, _)| value),
                issue,
            };
            ((d.dependent(), d.target()), value)
        })
        .collect()
}

fn changed<K: Copy + Ord, V: Copy + Eq>(
    a: BTreeMap<K, V>,
    b: BTreeMap<K, V>,
) -> impl Iterator<Item = (K, Option<V>, Option<V>)> {
    let keys: BTreeSet<_> = a.keys().chain(b.keys()).copied().collect();
    keys.into_iter().filter_map(move |key| {
        let before = a.get(&key).copied();
        let after = b.get(&key).copied();
        (before != after).then_some((key, before, after))
    })
}

impl Changes {
    pub(super) fn between(
        left: &Input,
        before: &Facts,
        right: &Input,
        after: &Facts,
    ) -> Option<Self> {
        let (a, b) = (before.as_ref().ok()?, after.as_ref().ok()?);
        let services = changed(services(left, a), services(right, b))
            .map(|(name, old, new)| ServiceChange {
                service: a.source().service_id(name),
                before: old.map(|(status, _)| status),
                after: new.map(|(status, _)| status),
                test_changed: matches!(
                    (old, new),
                    (Some((Health::Test, _)), Some((Health::Test, _)))
                ),
            })
            .collect();
        let dependencies = changed(edges(a), edges(b))
            .map(|((dependent, target), before, after)| DependencyChange {
                dependent: a.source().service_id(dependent),
                target: a.source().service_id(target),
                before,
                after,
            })
            .collect();
        Some(Self {
            services,
            dependencies,
        })
    }

    pub fn is_empty(&self) -> bool {
        self.services.is_empty() && self.dependencies.is_empty()
    }

    /// Explain only what this candidate adds to the editor. An optional
    /// dependency or missing local evidence cannot establish a startup gate.
    pub(super) fn explain_startup(&self, text: &mut String) {
        for edge in &self.dependencies {
            let Some(after) = edge.after else { continue };
            if edge.before.is_some_and(|old| {
                old.condition == after.condition
                    && old.required == after.required
                    && old.issue == after.issue
            }) {
                continue;
            }
            let dependent = edge.dependent.name();
            let target = edge.target.name();
            if let Some(issue) = after.issue {
                let _ = writeln!(
                    text,
                    "Proposed dependency from {dependent} to {target} · {issue}"
                );
                continue;
            }
            if !after.required {
                let _ = writeln!(
                    text,
                    "With this change, {target} would be optional for {dependent}."
                );
                continue;
            }
            let _ = write!(text, "With this change, {dependent} would wait for ");
            match after.condition {
                Condition::ServiceStarted => {
                    let _ = writeln!(text, "{target} to start.");
                }
                Condition::ServiceHealthy => {
                    let _ = writeln!(text, "the health check on {target} to pass.");
                }
                Condition::ServiceCompletedSuccessfully => {
                    let _ = writeln!(text, "{target} to finish successfully.");
                }
            }
        }
    }

    pub(super) fn render(&self, text: &mut String) {
        if self.is_empty() {
            text.push_str("  No changes to tracked services, health tests or dependencies\n");
        }
        for change in &self.services {
            let health = |value| match value {
                None => "absent",
                Some(Health::Unresolved) => "no local test",
                Some(Health::Disabled) => "health check disabled",
                Some(Health::Test) => "test defined",
            };
            if change.test_changed {
                let _ = writeln!(text, "  {} · test changed", change.service.name());
            } else {
                let _ = writeln!(
                    text,
                    "  {} · {} → {}",
                    change.service.name(),
                    health(change.before),
                    health(change.after)
                );
            }
        }
        for change in &self.dependencies {
            let _ = writeln!(
                text,
                "  {} depends on {} · {} → {}",
                change.dependent.name(),
                change.target.name(),
                describe(change.before),
                describe(change.after)
            );
        }
    }
}

fn describe(value: Option<DependencyValue>) -> String {
    let Some(value) = value else {
        return "absent".into();
    };
    let mut label = match value.condition {
        Condition::ServiceStarted => "service_started",
        Condition::ServiceHealthy => "service_healthy",
        Condition::ServiceCompletedSuccessfully => "service_completed_successfully",
    }
    .to_owned();
    if !value.required {
        label.push_str(" (optional)");
    }
    if value.restart {
        label.push_str(" (restart)");
    }
    if let Some(issue) = value.issue {
        let _ = write!(label, " [{issue}]");
    }
    label
}
