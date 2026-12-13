//! The order of a device's workspaces and of each workspace's topics, which every client shows.

use protocol::{CommandError, CommandOutput, StateChange, TopicId, WorkspaceId, reorder};

use super::{Core, internal, not_found};

impl Core {
    pub(super) fn reorder_workspace(
        &self,
        id: &WorkspaceId,
        index: u32,
    ) -> Result<CommandOutput, CommandError> {
        let mut inner = self.lock();
        let mut order: Vec<WorkspaceId> = inner
            .state
            .workspaces
            .iter()
            .map(|w| w.id.clone())
            .collect();
        if !order.contains(id) {
            return Err(not_found("workspace", id));
        }
        reorder(&mut order, id, index, |id| id);
        inner.store.reorder_workspaces(&order).map_err(internal)?;
        inner.emit(StateChange::WorkspaceReordered {
            workspace_id: id.clone(),
            index,
        });
        Ok(CommandOutput::Done)
    }

    pub(super) fn reorder_topic(
        &self,
        id: &TopicId,
        index: u32,
    ) -> Result<CommandOutput, CommandError> {
        let mut inner = self.lock();
        let mut order: Vec<TopicId> = inner
            .state
            .workspaces
            .iter()
            .find(|w| w.topics.iter().any(|t| &t.id == id))
            .ok_or_else(|| not_found("topic", id))?
            .topics
            .iter()
            .map(|t| t.id.clone())
            .collect();
        reorder(&mut order, id, index, |id| id);
        inner.store.reorder_topics(&order).map_err(internal)?;
        inner.emit(StateChange::TopicReordered {
            topic_id: id.clone(),
            index,
        });
        Ok(CommandOutput::Done)
    }
}
