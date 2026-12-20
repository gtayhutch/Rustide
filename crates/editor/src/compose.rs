//! Configuration evidence from a bounded, single-file Compose subset.
//! Only the caller holds the original snapshot. Results contain service names
//! and locations, never health test commands or environment values.
#[cfg(feature = "local-files")]
pub mod comparison;
mod parse;
mod syntax;

use crate::{DocumentId, Snapshot};
use std::fmt;
use std::ops::Range;
use std::path::{Component, Path};
use std::sync::Arc;

pub const EXTRACTOR_VERSION: u32 = 1;
pub const MAX_BYTES: usize = 1024 * 1024;
pub const MAX_LINES: usize = 16_384;
pub const MAX_LINE_BYTES: usize = 8192;
pub const MAX_SERVICES: usize = 256;
pub const MAX_DEPENDENCIES: usize = 1024;
pub const MAX_NAME_BYTES: usize = 128;
pub const MAX_LIST_ITEMS: usize = 256;

/// One host-selected file in the current workspace. No filesystem authority.
#[derive(Clone, Eq, PartialEq)]
pub struct Source {
    path: Arc<Path>,
    document: DocumentId,
    revision: u64,
    extractor_version: u32,
    proposal: Option<crate::agent::ProposalId>,
}

impl Source {
    fn service_id(&self, name: &str) -> ServiceId {
        ServiceId {
            path: self.path.clone(),
            name: name.to_owned(),
        }
    }

    pub fn path(&self) -> &Path {
        &self.path
    }
    pub fn document(&self) -> DocumentId {
        self.document
    }
    pub fn revision(&self) -> u64 {
        self.revision
    }
    pub fn extractor_version(&self) -> u32 {
        self.extractor_version
    }
    /// Projected evidence belongs only to this candidate, never to its base
    /// revision in the editable document.
    pub fn proposal(&self) -> Option<crate::agent::ProposalId> {
        self.proposal
    }
}

#[derive(Clone)]
pub struct Input {
    source: Arc<Source>,
    text: Arc<String>,
}

#[derive(Debug, Eq, PartialEq)]
pub struct InvalidPath;

impl fmt::Display for InvalidPath {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("Supply one workspace-relative Compose file name.")
    }
}
impl std::error::Error for InvalidPath {}

pub(crate) fn valid_source_path(path: &Path) -> bool {
    let Some(value) = path.to_str() else {
        return false;
    };
    value.len() <= 4096
        && !value.chars().any(char::is_control)
        && !value.contains(':')
        && !value
            .split(std::path::is_separator)
            .any(|s| matches!(s, "" | "." | ".."))
        && (cfg!(windows) || !value.contains('\\'))
        && path
            .components()
            .all(|part| matches!(part, Component::Normal(_)))
}

pub(crate) fn valid_service_name(name: &str) -> bool {
    !name.is_empty()
        && name.len() <= MAX_NAME_BYTES
        && name
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'_' | b'-'))
}

impl Input {
    /// Supply a workspace-relative label and the exact editor snapshot.
    /// The module never opens that path or resolves it against a directory.
    pub fn new(path: impl AsRef<Path>, snapshot: &Snapshot) -> Result<Self, InvalidPath> {
        let path = path.as_ref();
        if !valid_source_path(path) {
            return Err(InvalidPath);
        }
        Ok(Self {
            source: Arc::new(Source {
                path: path.into(),
                document: snapshot.id(),
                revision: snapshot.revision(),
                extractor_version: EXTRACTOR_VERSION,
                proposal: None,
            }),
            text: snapshot.text.clone(),
        })
    }

    pub fn source(&self) -> &Source {
        &self.source
    }

    /// Explicit, synchronous and pure. Run off the UI thread. A fatal error
    /// discards all facts, including those before the unsupported construct.
    pub fn analyze(&self) -> Result<Analysis, Error> {
        parse::analyze(self)
    }
}

/// Half-open UTF-8 bytes and a one-based physical line and byte column.
#[derive(Clone)]
pub struct Evidence {
    source: Arc<Source>,
    range: Range<usize>,
    line: usize,
    byte_column: usize,
}

impl Evidence {
    pub fn source(&self) -> &Source {
        &self.source
    }
    pub fn range(&self) -> Range<usize> {
        self.range.clone()
    }
    pub fn line(&self) -> usize {
        self.line
    }
    pub fn byte_column(&self) -> usize {
        self.byte_column
    }

    /// Even an identical edit followed by undo has a new revision.
    pub fn resolve<'a>(&self, input: &'a Input) -> Option<&'a str> {
        if self.source != input.source {
            return None;
        }
        input.text.get(self.range())
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum ErrorKind {
    Limit,
    Malformed,
    Indentation,
    Duplicate,
    MissingServices,
    InvalidName,
    Unsupported,
    Interpolation,
    InvalidCondition,
    InvalidHealthCheck,
}

pub struct Error {
    kind: ErrorKind,
    evidence: Evidence,
}

impl Error {
    pub fn kind(&self) -> ErrorKind {
        self.kind
    }
    pub fn evidence(&self) -> &Evidence {
        &self.evidence
    }
}

impl fmt::Display for Error {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let reason = match self.kind {
            ErrorKind::Limit => "Compose analysis limit exceeded",
            ErrorKind::Malformed => "Expected a supported mapping, list or scalar",
            ErrorKind::Indentation => "Inconsistent indentation or unexpected child",
            ErrorKind::Duplicate => "Duplicate key or dependency",
            ErrorKind::MissingServices => "Expected a services mapping",
            ErrorKind::InvalidName => "Unsupported service name",
            ErrorKind::Unsupported => "Unsupported Compose or YAML construct",
            ErrorKind::Interpolation => "Cannot resolve interpolation from this snapshot",
            ErrorKind::InvalidCondition => "Expected a supported dependency condition",
            ErrorKind::InvalidHealthCheck => "Invalid or conflicting health check settings",
        };
        write!(
            f,
            "{reason} at line {}, byte column {}.",
            self.evidence.line, self.evidence.byte_column
        )
    }
}

impl fmt::Debug for Error {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        fmt::Display::fmt(self, f)
    }
}
impl std::error::Error for Error {}

/// Stable within one workspace, independent of source order and revision.
/// This is a reference, never authority to open a file or start a service.
#[derive(Clone, Eq, PartialEq, Ord, PartialOrd, Hash)]
pub struct ServiceId {
    path: Arc<Path>,
    name: String,
}

impl fmt::Debug for ServiceId {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("ServiceId(..)")
    }
}

#[derive(Debug, Eq, PartialEq)]
pub struct InvalidServiceId;

impl fmt::Display for InvalidServiceId {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("Supply a relative Compose path and a valid service name.")
    }
}
impl std::error::Error for InvalidServiceId {}

impl ServiceId {
    pub fn new(path: impl AsRef<Path>, name: &str) -> Result<Self, InvalidServiceId> {
        let path = path.as_ref();
        if !valid_source_path(path) || !valid_service_name(name) {
            return Err(InvalidServiceId);
        }
        Ok(Self {
            path: path.into(),
            name: name.into(),
        })
    }

    pub fn path(&self) -> &Path {
        &self.path
    }

    pub fn name(&self) -> &str {
        &self.name
    }
}

pub struct Service {
    name: String,
    declaration: Evidence,
    healthcheck: HealthCheck,
}

impl Service {
    pub fn id(&self) -> ServiceId {
        self.declaration.source.service_id(&self.name)
    }

    pub fn name(&self) -> &str {
        &self.name
    }
    pub fn declaration(&self) -> &Evidence {
        &self.declaration
    }
    pub fn healthcheck(&self) -> &HealthCheck {
        &self.healthcheck
    }
}

/// Only local configuration. An image may provide a check of its own.
pub enum HealthCheck {
    Unresolved,
    Disabled(Evidence),
    Test(Evidence),
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Condition {
    ServiceStarted,
    ServiceHealthy,
    ServiceCompletedSuccessfully,
}

/// Within the current workspace one relative path identifies one Compose
/// project. Identity excludes revision, presentation order and all properties.
#[derive(Clone, Copy, Eq, PartialEq, Hash)]
pub struct DependencyKey<'a> {
    pub project: &'a Path,
    pub dependent: &'a str,
    pub target: &'a str,
}

pub struct Dependency {
    dependent: String,
    target: String,
    declaration: Evidence,
    depends_on_source: Evidence,
    target_source: Evidence,
    condition: Condition,
    condition_source: Option<Evidence>,
    required: Option<(bool, Evidence)>,
    restart: Option<(bool, Evidence)>,
}

impl Dependency {
    pub fn key(&self) -> DependencyKey<'_> {
        DependencyKey {
            project: self.declaration.source.path(),
            dependent: &self.dependent,
            target: &self.target,
        }
    }
    pub fn dependent(&self) -> &str {
        &self.dependent
    }
    pub fn target(&self) -> &str {
        &self.target
    }
    pub fn declaration(&self) -> &Evidence {
        &self.declaration
    }
    /// The explicit `depends_on` key, shared by sibling entries.
    pub fn depends_on_source(&self) -> &Evidence {
        &self.depends_on_source
    }
    pub fn target_source(&self) -> &Evidence {
        &self.target_source
    }
    pub fn condition(&self) -> Condition {
        self.condition
    }
    /// Short syntax implies `ServiceStarted`. It has no condition token.
    pub fn condition_source(&self) -> Option<&Evidence> {
        self.condition_source.as_ref()
    }
    /// An absent `required` defaults to true.
    pub fn required(&self) -> Option<(bool, &Evidence)> {
        self.required.as_ref().map(|(v, e)| (*v, e))
    }
    /// An absent `restart` defaults to false.
    pub fn restart(&self) -> Option<(bool, &Evidence)> {
        self.restart.as_ref().map(|(v, e)| (*v, e))
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Issue {
    MissingService,
    MissingHealthCheck,
    DisabledHealthCheck,
}

impl fmt::Display for Issue {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            Self::MissingService => "This file has no declaration for the dependency.",
            Self::MissingHealthCheck => {
                "The dependency requires health but this file provides no test."
            }
            Self::DisabledHealthCheck => {
                "The dependency requires health but this file disables the check."
            }
        })
    }
}

/// A valid declaration with missing or conflicting configuration evidence.
pub struct Diagnostic {
    dependency: usize,
    issue: Issue,
    evidence: Evidence,
    related: Option<Evidence>,
}

impl Diagnostic {
    pub fn dependency_index(&self) -> usize {
        self.dependency
    }
    pub fn issue(&self) -> Issue {
        self.issue
    }
    pub fn evidence(&self) -> &Evidence {
        &self.evidence
    }
    pub fn related(&self) -> Option<&Evidence> {
        self.related.as_ref()
    }
}

pub struct Analysis {
    source: Arc<Source>,
    services: Vec<Service>,
    dependencies: Vec<Dependency>,
    diagnostics: Vec<Diagnostic>,
}

impl Analysis {
    pub fn source(&self) -> &Source {
        &self.source
    }
    pub fn services(&self) -> &[Service] {
        &self.services
    }
    pub fn service(&self, name: &str) -> Option<&Service> {
        self.services.iter().find(|s| s.name == name)
    }
    pub fn service_by_id(&self, id: &ServiceId) -> Option<&Service> {
        if self.source.path() != id.path() {
            return None;
        }
        self.service(id.name())
    }
    pub fn dependencies(&self) -> &[Dependency] {
        &self.dependencies
    }
    pub fn diagnostics(&self) -> &[Diagnostic] {
        &self.diagnostics
    }
}
