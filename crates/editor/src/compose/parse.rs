use super::syntax::{self, Field, Token};
use super::{
    Analysis, Condition, Dependency, Diagnostic, Error, ErrorKind::*, HealthCheck, Input, Issue,
    MAX_DEPENDENCIES, MAX_NAME_BYTES, MAX_SERVICES, Service,
};
use std::collections::BTreeSet;

pub(super) fn analyze(input: &Input) -> Result<Analysis, Error> {
    let rows = syntax::lines(input)?;
    let mut services = None;
    for field in syntax::mapping(&rows)? {
        match field.key.text {
            "services" => services = Some(field),
            "version" | "name" => {
                field.value.scalar()?;
            }
            _ => return Err(field.key.error(Unsupported)),
        }
    }
    let services = services.ok_or_else(|| syntax::origin(input).error(MissingServices))?;
    let mut facts = Analysis {
        source: input.source.clone(),
        services: Vec::new(),
        dependencies: Vec::new(),
        diagnostics: Vec::new(),
    };
    for service in services.mapping()? {
        if facts.services.len() == MAX_SERVICES {
            return Err(service.key.error(Limit));
        }
        name(service.key)?;
        let mut healthcheck = HealthCheck::Unresolved;
        for field in service.mapping()? {
            match field.key.text {
                "depends_on" => dependencies(service.key, field, &mut facts.dependencies)?,
                "healthcheck" => healthcheck = health(field)?,
                _ => unrelated(field)?,
            }
        }
        facts.services.push(Service {
            name: service.key.text.to_owned(),
            declaration: service.key.evidence(),
            healthcheck,
        });
    }
    // A dependency may precede its target. Do not invent services or infer
    // relationships from command text, environment, ports or service names.
    for (index, edge) in facts.dependencies.iter().enumerate() {
        if let Some(issue) = diagnose(index, edge, facts.service(edge.target())) {
            facts.diagnostics.push(issue);
        }
    }
    Ok(facts)
}

fn name(token: Token<'_>) -> Result<(), Error> {
    if token.text.len() > MAX_NAME_BYTES {
        return Err(token.error(Limit));
    }
    if !token.is_string()
        || token.text.is_empty()
        || !token
            .text
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'_' | b'-'))
    {
        return Err(token.error(InvalidName));
    }
    Ok(())
}

fn unrelated(field: Field<'_>) -> Result<(), Error> {
    match field.key.text {
        "image" | "build" | "container_name" | "restart" | "working_dir" | "hostname" | "user" => {
            field.value.scalar()?;
        }
        "command" | "entrypoint" | "env_file" if !field.is_list() => {
            field.value.scalar()?;
        }
        "environment" | "labels" if !field.is_list() => {
            for entry in field.mapping()? {
                if !entry.value.text.is_empty() || !entry.children.is_empty() {
                    entry.value.scalar()?;
                }
            }
        }
        "command" | "entrypoint" | "env_file" | "environment" | "labels" | "ports" | "expose"
        | "volumes" | "networks" | "links" => {
            field.list()?;
        }
        _ => return Err(field.key.error(Unsupported)),
    }
    Ok(())
}

fn dependencies(
    dependent: Token<'_>,
    field: Field<'_>,
    output: &mut Vec<Dependency>,
) -> Result<(), Error> {
    let mut seen = BTreeSet::new();
    if field.is_list() {
        for target in field.list()? {
            if !seen.insert(target.text) {
                return Err(target.error(Duplicate));
            }
            output.push(edge(dependent, field.key, target, output.len())?);
        }
    } else {
        for entry in field.mapping()? {
            let mut dep = edge(dependent, field.key, entry.key, output.len())?;
            dep.declaration = entry.declaration();
            for setting in entry.mapping()? {
                match setting.key.text {
                    "condition" => {
                        let token = setting.value.scalar()?;
                        dep.condition = match token.text {
                            "service_started" => Condition::ServiceStarted,
                            "service_healthy" => Condition::ServiceHealthy,
                            "service_completed_successfully" => {
                                Condition::ServiceCompletedSuccessfully
                            }
                            _ => return Err(token.error(InvalidCondition)),
                        };
                        dep.condition_source = Some(token.evidence());
                    }
                    "required" => {
                        dep.required = Some((setting.boolean()?, setting.value.evidence()))
                    }
                    "restart" => dep.restart = Some((setting.boolean()?, setting.value.evidence())),
                    _ => return Err(setting.key.error(Unsupported)),
                }
            }
            if dep.condition_source.is_none() {
                return Err(entry.key.error(InvalidCondition));
            }
            output.push(dep);
        }
    }
    Ok(())
}

fn edge(
    dependent: Token<'_>,
    relation: Token<'_>,
    target: Token<'_>,
    count: usize,
) -> Result<Dependency, Error> {
    if count == MAX_DEPENDENCIES {
        return Err(target.error(Limit));
    }
    name(target)?;
    Ok(Dependency {
        dependent: dependent.text.to_owned(),
        target: target.text.to_owned(),
        declaration: target.evidence(),
        depends_on_source: relation.evidence(),
        target_source: target.evidence(),
        condition: Condition::ServiceStarted,
        condition_source: None,
        required: None,
        restart: None,
    })
}

fn health(field: Field<'_>) -> Result<HealthCheck, Error> {
    let mut test = None;
    let mut disabled = None;
    for entry in field.mapping()? {
        match entry.key.text {
            "test" => test = Some(entry),
            "disable" => {
                if entry.boolean()? {
                    disabled = Some(entry);
                }
            }
            "interval" | "timeout" | "retries" | "start_period" | "start_interval" => {
                entry.value.scalar()?;
            }
            _ => return Err(entry.key.error(Unsupported)),
        }
    }
    match (disabled, test) {
        (Some(_), Some(test)) => Err(test.key.error(InvalidHealthCheck)),
        (Some(setting), None) => Ok(HealthCheck::Disabled(setting.declaration())),
        (None, None) => Ok(HealthCheck::Unresolved),
        (None, Some(test)) => health_test(test),
    }
}

fn health_test(test: Field<'_>) -> Result<HealthCheck, Error> {
    let invalid = || test.key.error(InvalidHealthCheck);
    if test.is_list() {
        let args = test.list()?;
        let Some((mode, command)) = args.split_first() else {
            return Err(invalid());
        };
        match mode.text {
            "NONE" if command.is_empty() => return Ok(HealthCheck::Disabled(test.contents())),
            "CMD" if !command.is_empty() => {}
            "CMD-SHELL" if command.len() == 1 => {}
            _ => return Err(mode.error(InvalidHealthCheck)),
        }
        if command[0].text.trim().is_empty() || command.iter().any(|arg| !arg.is_string()) {
            return Err(invalid());
        }
    } else {
        // Scalar NONE is a command. Only the one-item list disables the test.
        let command = test.value.scalar()?;
        if command.text.trim().is_empty() || !command.is_string() {
            return Err(invalid());
        }
    }
    Ok(HealthCheck::Test(test.contents()))
}

fn diagnose(index: usize, edge: &Dependency, target: Option<&Service>) -> Option<Diagnostic> {
    let (issue, at, related) = match target {
        None => (Issue::MissingService, edge.target_source(), None),
        Some(_) if edge.condition() != Condition::ServiceHealthy => return None,
        Some(service) => {
            let at = edge.condition_source()?;
            match service.healthcheck() {
                HealthCheck::Test(_) => return None,
                HealthCheck::Unresolved => {
                    (Issue::MissingHealthCheck, at, Some(service.declaration()))
                }
                HealthCheck::Disabled(span) => (Issue::DisabledHealthCheck, at, Some(span)),
            }
        }
    };
    Some(Diagnostic {
        dependency: index,
        issue,
        evidence: at.clone(),
        related: related.cloned(),
    })
}
