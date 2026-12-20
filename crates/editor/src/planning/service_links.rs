//! Developer-authored references. A node and its card have independent links,
//! including after conversion. A link supplies no evidence or access rights.
use super::{MindMap, NodeId, Plan, PlanError, Task, TaskId};
use crate::compose::ServiceId;

pub const MAX_SERVICE_LINKS: usize = 256;

#[derive(Clone, Copy, Debug, Eq, Hash, PartialEq)]
pub enum ServiceOwner {
    Task(TaskId),
    Node(NodeId),
}

impl ServiceOwner {
    pub(super) fn validate(self, tasks: &[Task], map: &MindMap) -> Result<(), PlanError> {
        match self {
            Self::Task(id) if !tasks.iter().any(|task| task.id() == id) => {
                Err(PlanError::UnknownTask)
            }
            Self::Node(id) if !map.nodes.iter().any(|node| node.id == id) => {
                Err(PlanError::UnknownNode)
            }
            _ => Ok(()),
        }
    }
}

#[derive(Clone, Eq, Hash, PartialEq)]
pub struct ServiceLink {
    pub(super) owner: ServiceOwner,
    pub(super) service: ServiceId,
}

impl ServiceLink {
    pub fn owner(&self) -> ServiceOwner {
        self.owner
    }

    pub fn service(&self) -> &ServiceId {
        &self.service
    }
}

impl Plan {
    /// In authored order. A missing or renamed service keeps its original key.
    pub fn service_links(&self) -> &[ServiceLink] {
        &self.service_links
    }

    pub fn link_service(
        &mut self,
        owner: ServiceOwner,
        service: &ServiceId,
    ) -> Result<(), PlanError> {
        self.editable()?;
        owner.validate(&self.tasks, &self.map)?;
        let link = ServiceLink {
            owner,
            service: service.clone(),
        };
        if self.service_links.contains(&link) {
            return Err(PlanError::InvalidServiceLink);
        }
        if self.service_links.len() >= MAX_SERVICE_LINKS {
            return Err(PlanError::Limit);
        }
        self.service_links.push(link);
        self.cancel_board_action();
        Ok(())
    }

    pub fn unlink_service(
        &mut self,
        owner: ServiceOwner,
        service: &ServiceId,
    ) -> Result<(), PlanError> {
        self.editable()?;
        let i = self
            .service_links
            .iter()
            .position(|link| link.owner == owner && &link.service == service)
            .ok_or(PlanError::InvalidServiceLink)?;
        self.service_links.remove(i);
        self.cancel_board_action();
        Ok(())
    }
}
