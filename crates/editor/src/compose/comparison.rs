//! Local configuration comparisons. The session captures one saved baseline,
//! one live input and, optionally, the exact edit currently under review.
//! No source strings or health commands are retained in the result.
mod changes;
pub use changes::{Changes, DependencyChange, DependencyValue, Health, ServiceChange};

use super::{Analysis, Error, ErrorKind, Input, MAX_BYTES, Source, syntax};
use crate::agent::{Preview, ProposalId};
use std::fmt::Write;
use std::ops::Range;
use std::sync::Arc;

/// Only the workspace can supply a reviewed edit. Do not use a display diff
/// or a partially received provider message to construct an input.
pub(crate) struct Projection {
    id: ProposalId,
    range: Range<usize>,
    replacement: String,
}

impl Projection {
    pub(crate) fn capture(live: &Input, preview: Preview<'_>) -> Option<Self> {
        if preview.document != live.source.document()
            || preview.revision != live.source.revision()
            || live.text.get(preview.range.clone()) != Some(preview.before)
        {
            return None;
        }
        Some(Self {
            id: preview.id,
            range: preview.range,
            replacement: preview.after.to_owned(),
        })
    }

    fn apply(self, live: &Input) -> Result<Input, Error> {
        let mut input = Input {
            source: Arc::new(Source {
                proposal: Some(self.id),
                ..live.source.as_ref().clone()
            }),
            text: live.text.clone(),
        };
        let size = (live.text.len() - self.range.len()).checked_add(self.replacement.len());
        let Some(size) = size.filter(|&n| n <= MAX_BYTES) else {
            return Err(syntax::origin(&input).error(ErrorKind::Limit));
        };
        let mut text = String::with_capacity(size);
        text.push_str(&live.text[..self.range.start]);
        text.push_str(&self.replacement);
        text.push_str(&live.text[self.range.end..]);
        input.text = Arc::new(text);
        Ok(input)
    }
}

type Facts = Result<Arc<Analysis>, Arc<Error>>;

fn inspect(input: &Input) -> Facts {
    input.analyze().map(Arc::new).map_err(Arc::new)
}

/// Immutable display data. Unavailable comparisons are distinct from an empty
/// change set. A malformed layer does not erase the other layers' evidence.
pub struct Comparison {
    saved: Facts,
    unsaved: Facts,
    proposed: Option<Facts>,
    local: Option<Changes>,
    candidate: Option<Changes>,
    combined: Option<Changes>,
}

impl Comparison {
    pub(crate) fn analyze(saved: Input, live: Input, edit: Option<Projection>) -> Self {
        let base = inspect(&saved);
        let current = if saved.source == live.source {
            base.clone()
        } else {
            inspect(&live)
        };
        let local = Changes::between(&saved, &base, &live, &current);
        let mut result = Self {
            saved: base,
            unsaved: current,
            proposed: None,
            local,
            candidate: None,
            combined: None,
        };
        if let Some(edit) = edit {
            result.proposed = Some(match edit.apply(&live) {
                Ok(projected) => {
                    let next = inspect(&projected);
                    result.candidate = Changes::between(&live, &result.unsaved, &projected, &next);
                    result.combined = Changes::between(&saved, &result.saved, &projected, &next);
                    next
                }
                Err(error) => Err(Arc::new(error)),
            });
        }
        result
    }

    pub fn saved(&self) -> Result<&Analysis, &Error> {
        self.saved.as_deref().map_err(AsRef::as_ref)
    }

    /// The actual editor revision, including when its bytes match the baseline.
    pub fn unsaved(&self) -> Result<&Analysis, &Error> {
        self.unsaved.as_deref().map_err(AsRef::as_ref)
    }

    pub fn proposed(&self) -> Option<Result<&Analysis, &Error>> {
        self.proposed
            .as_ref()
            .map(|r| r.as_deref().map_err(AsRef::as_ref))
    }

    /// Saved to editor.
    pub fn unsaved_changes(&self) -> Option<&Changes> {
        self.local.as_ref()
    }

    /// Editor to proposal. Excludes changes made before the review.
    pub fn proposed_changes(&self) -> Option<&Changes> {
        self.candidate.as_ref()
    }

    /// Saved to proposal, including prior local edits.
    pub fn combined_changes(&self) -> Option<&Changes> {
        self.combined.as_ref()
    }

    /// Local display only. Service names are private workspace content.
    pub fn render_text(&self) -> String {
        let mut out = String::from(
            "Compose configuration · service names, health tests and dependencies only\n",
        );
        for (label, facts) in [
            ("Saved", Some(self.saved())),
            ("Unsaved", Some(self.unsaved())),
            ("Proposed", self.proposed()),
        ] {
            match facts {
                Some(Ok(a)) => {
                    let _ = writeln!(
                        out,
                        "{label} · services {}, dependencies {}, warnings {}",
                        a.services().len(),
                        a.dependencies().len(),
                        a.diagnostics().len()
                    );
                }
                Some(Err(e)) => {
                    let _ = writeln!(out, "{label} · {e}");
                }
                None => out.push_str("Proposed · no active proposal\n"),
            }
        }
        if let Some(changes) = self.proposed_changes() {
            changes.explain_startup(&mut out);
        }
        for (label, changes) in [
            ("Saved → Unsaved", self.unsaved_changes()),
            ("Unsaved → Proposed", self.proposed_changes()),
            ("Saved → Proposed", self.combined_changes()),
        ] {
            if let Some(changes) = changes {
                let _ = writeln!(out, "{label}");
                changes.render(&mut out);
            }
        }
        out
    }
}
