//! Test receiver for one continuous offscreen session.
use super::*;
use rustide_editor::{
    agent::{Preview, RunStatus},
    workspace::ReviewPanel,
};

#[derive(Default)]
pub(crate) struct Reader(Model);

impl Reader {
    pub(crate) fn follow(&mut self, ui: &Workbench<'_>, status: RunStatus) {
        self.0.announcements.follow(ui, status);
    }

    pub(crate) fn observe(&mut self, status: RunStatus) -> bool {
        self.0.announcements.observe(status)
    }

    pub(crate) fn read(
        &mut self,
        ui: &Workbench<'_>,
        text: &mut Text,
        expected: Option<&str>,
    ) -> TreeUpdate {
        let tree = self.0.project(ui, text).unwrap();
        tree.verify();
        let update = tree.update;
        let status = update.nodes.iter().find(|(id, _)| *id == STATUS);
        assert_eq!(status.and_then(|(_, n)| n.label()), expected);
        let focused = if ui.frame().source_focused() {
            tree.editor.unwrap().id
        } else {
            let target = ui.frame().focus().unwrap();
            tree.controls.iter().find(|(_, t)| *t == target).unwrap().0
        };
        assert_eq!(update.focus, focused);
        update
    }

    pub(crate) fn review(
        &mut self,
        ui: &Workbench<'_>,
        panel: &ReviewPanel,
    ) -> Result<review::Review, Error> {
        let diff = panel.diff.as_ref().ok_or(Error::Hidden)?;
        let view = Preview {
            id: diff.id(),
            document: panel.id.document,
            revision: diff.revision(),
            range: diff.range(),
            before: diff.before(),
            after: diff.after(),
        };
        self.0.review(ui, &view)
    }
}
