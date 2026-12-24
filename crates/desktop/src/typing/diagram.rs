//! Serialized synthetic project operations. The coordinator analyzes a
//! snapshot outside both the window and recovery threads. No tool execution.
use super::Reply;
use rustide_editor::{
    DocumentId,
    planning::{Plan, PlanError},
    workbench::{
        SourceInput, SourcePosition,
        board::diagram::{Action, Job, Scene},
    },
    workspace::{
        FileError, RecoveryWorker, Session, ViewState,
        diagram::{DiagramEdit, DiagramItem, DiagramRequest},
    },
};

fn on_worker<T: Send + 'static>(
    worker: &RecoveryWorker,
    f: impl FnOnce(&mut Session) -> T + Send + 'static,
) -> Result<T, &'static str> {
    worker
        .submit(f)
        .map_err(|_| "diagram worker unavailable")?
        .recv()
        .map_err(|_| "diagram worker stopped")
}

fn capture(
    s: &mut Session,
    id: DocumentId,
    revision: u64,
    position: Option<SourcePosition>,
) -> Result<(Plan, DiagramRequest), PlanError> {
    let tab = s.tab(id)?;
    if s.active_tab() != Some(id) || tab.revision() != revision {
        return Err(PlanError::Stale);
    }
    let plan = s.plan()?;
    if plan.has_interrupted_write() {
        return Err(PlanError::RecoveryRequired);
    }
    if plan.needs_migration() {
        return Err(PlanError::MigrationRequired);
    }
    if let Some(pos) = position {
        s.set_view(
            &tab,
            ViewState {
                anchor: pos.anchor,
                cursor: pos.cursor,
                top_byte: pos.top_byte,
                horizontal_columns: pos.horizontal_columns,
            },
        )?;
    }
    let req = s.request_diagram(&s.tab(id)?)?;
    Ok((plan, req))
}

fn analyze(
    worker: &RecoveryWorker,
    id: DocumentId,
    revision: u64,
    position: Option<SourcePosition>,
) -> Result<Reply, &'static str> {
    let Ok((plan, request)) = on_worker(worker, move |s| capture(s, id, revision, position))?
    else {
        return Ok(Reply::Diagram(None));
    };
    let result = request.analyze();
    on_worker(worker, move |s| {
        let scene = (|| {
            s.publish_diagram(result).ok()?;
            let tab = s.tab(id).ok()?;
            let view = s.diagram_view(&tab, &plan).ok()?;
            let conflict = s.file(id).and_then(|file| file.check_disk()).is_err();
            Some(Box::new(Scene {
                plan,
                view,
                id,
                revision,
                unsaved_source: tab.is_dirty(),
                dirty: false,
                blocked: conflict.then_some("Disk changed or unavailable. Check the editor."),
                message: None,
            }))
        })();
        Reply::Diagram(scene)
    })
}

fn apply(s: &mut Session, d: &mut Scene, op: Action) -> Result<(), PlanError> {
    let view = &d.view;
    let plan = &mut d.plan;
    match op {
        Action::Navigate(key) => s.diagram_key(view, key)?,
        Action::Pick(item) => s.focus_diagram(view, item)?,
        Action::Move(index, pos) => {
            if view.selected() == Some(DiagramItem::Service(index)) {
                s.edit_diagram_node(view, plan, DiagramEdit::Move(pos))?;
            } else {
                s.focus_diagram(view, DiagramItem::Service(index))?;
                let fresh = s.diagram_view(&s.tab(d.id)?, plan)?;
                s.edit_diagram_node(&fresh, plan, DiagramEdit::Move(pos))?;
            }
            d.dirty = true;
        }
        Action::Reset => {
            s.edit_diagram_node(view, plan, DiagramEdit::ResetPosition)?;
            d.dirty = true;
        }
        Action::Note(note) => {
            s.edit_diagram_node(view, plan, DiagramEdit::Note(&note))?;
            d.dirty = true;
        }
        Action::Save => {
            s.save_diagram_plan(view, plan)?;
            d.dirty = false;
            d.message = Some("Private annotations saved.");
        }
        Action::Jump(part) => s.jump_diagram(view, part)?,
    }
    Ok(())
}

fn step(s: &mut Session, mut d: Box<Scene>, op: Action) -> Result<SourceInput, Box<Scene>> {
    if !d.current() {
        return Err(d);
    }
    d.message = None;
    let id = d.id;
    let jumping = matches!(op, Action::Jump(_));
    let saving = matches!(op, Action::Save);
    if (d.dirty && jumping) || (!d.dirty && saving) {
        return Err(d);
    }
    if s.active_tab() != Some(id) || !s.tab(id).is_ok_and(|tab| tab.revision() == d.revision) {
        d.blocked = Some("The active document changed.");
        return Err(d);
    }
    // A jump and a save also validate disk inside the session operation.
    if !jumping && !saving && s.file(id).and_then(|f| f.check_disk()).is_err() {
        d.blocked = Some("Disk changed or unavailable. Check the editor.");
        return Err(d);
    }
    match apply(s, &mut d, op) {
        Ok(()) if jumping => return Ok(s.source_input()),
        Ok(()) => {}
        Err(_) if saving => d.blocked = Some("Save refused. Inspect this copy before reopening."),
        Err(PlanError::Storage(FileError::Conflict(_))) => {
            d.blocked = Some("Disk changed. Source jump refused.")
        }
        Err(PlanError::Storage(_) | PlanError::Stale) => {
            d.blocked = Some("Evidence changed. Action refused.")
        }
        Err(_) => d.message = Some("Annotation refused. Check its size and position."),
    }
    if d.blocked.is_none() {
        if let Some(view) = s
            .tab(id)
            .ok()
            .and_then(|t| s.diagram_view(&t, &d.plan).ok())
        {
            d.view = view;
        } else {
            d.blocked = Some("Evidence changed. Refresh required.");
        }
    }
    Err(d)
}

pub(super) fn resolve(worker: &RecoveryWorker, job: Job) -> Result<Reply, &'static str> {
    let input = match job {
        Job::Open(id, rev, pos) => return analyze(worker, id, rev, Some(pos)),
        Job::Refresh(d) if !d.dirty => return analyze(worker, d.id, d.revision, None),
        Job::Refresh(d) => return Ok(Reply::Diagram(Some(d))),
        Job::Action(d, op) => match on_worker(worker, move |s| step(s, d, op))? {
            Ok(input) => input,
            Err(d) => return Ok(Reply::Diagram(Some(d))),
        },
        Job::Exit => on_worker(worker, |s| s.source_input())?,
    };
    Ok(Reply::Page(Box::new(
        input
            .prepare_editor()
            .map_err(|_| "invalid diagram source page")?,
    )))
}
