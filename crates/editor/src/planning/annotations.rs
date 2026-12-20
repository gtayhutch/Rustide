//! Developer annotations are independent of extracted facts. Neither a refresh
//! nor the disappearance of a service changes its note or placement.
use super::{MAX_TEXT, MapPosition, Plan, PlanError, validate_text};
use crate::compose::ServiceId;
use std::path::Path;

pub const MAX_SERVICE_ANNOTATIONS: usize = 256;

#[derive(Clone, Eq, PartialEq)]
pub struct ServiceAnnotation {
    id: ServiceId,
    position: Option<MapPosition>,
    note: String,
}

impl ServiceAnnotation {
    pub fn id(&self) -> &ServiceId {
        &self.id
    }

    pub fn path(&self) -> &Path {
        self.id.path()
    }

    pub fn service(&self) -> &str {
        self.id.name()
    }

    pub fn position(&self) -> Option<MapPosition> {
        self.position
    }

    pub fn note(&self) -> &str {
        &self.note
    }

    pub(super) fn checked(
        path: &Path,
        service: &str,
        position: Option<MapPosition>,
        note: &str,
    ) -> Result<Option<Self>, PlanError> {
        let id = ServiceId::new(path, service).map_err(|_| PlanError::InvalidService)?;
        if position.is_none() && note.is_empty() {
            return Ok(None);
        }
        if let Some(position) = position {
            position.validate()?;
        }
        if !note.is_empty() {
            validate_text(note, MAX_TEXT)?;
        }
        Ok(Some(Self {
            id,
            position,
            note: note.to_owned(),
        }))
    }
}

impl Plan {
    /// Includes annotations for services absent from the current snapshot.
    pub fn service_annotations(&self) -> &[ServiceAnnotation] {
        &self.annotations
    }

    /// Replace the developer's position and note for one exact path and name.
    /// Passing no position and an empty note removes only this annotation.
    pub fn set_service_annotation(
        &mut self,
        path: &Path,
        service: &str,
        position: Option<MapPosition>,
        note: &str,
    ) -> Result<(), PlanError> {
        self.editable()?;
        let value = ServiceAnnotation::checked(path, service, position, note)?;
        let index = self
            .annotations
            .iter()
            .position(|a| a.path() == path && a.service() == service);
        match (index, value) {
            (Some(i), Some(value)) => self.annotations[i] = value,
            (Some(i), None) => {
                self.annotations.remove(i);
            }
            (None, Some(value)) => {
                if self.annotations.len() >= MAX_SERVICE_ANNOTATIONS {
                    return Err(PlanError::Limit);
                }
                self.annotations.push(value);
            }
            (None, None) => return Ok(()),
        }
        self.cancel_board_action();
        Ok(())
    }
}
