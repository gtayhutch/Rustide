//! One synthetic Windows project, one recovery worker, keyboard commands only.
use super::*;
use crate::{
    accessibility::{review::Review, walkthrough::Reader},
    controls,
};
use NamedKey as N;
use accesskit::{Node, NodeId, Role, TreeUpdate};
use rustide_editor::{
    agent::{Call, Limits, Part, Scripted, State},
    workspace::{
        ReviewDiff, ReviewId, Session,
        controls::{
            ApprovalPrompt, InputContext, Invocation, Key as ControlKey, Platform, Shortcut,
        },
    },
};

const ORIGINAL: &str = "cafe\u{301} mode\r\nkeep\r\nlast\r\n";
const EDITED: &str = "cafe\u{301} mode!\r\nkeep\r\nlast\r\n";
const PROPOSED: &str = "first\r\nkeep\r\nfinal\r\n";

fn node(tree: &TreeUpdate, id: NodeId) -> &Node {
    &tree.nodes.iter().find(|(key, _)| *key == id).unwrap().1
}

fn focus(tree: &TreeUpdate) -> &Node {
    node(tree, tree.focus)
}

impl View {
    pub(super) fn session<T: Send + 'static>(
        &self,
        f: impl FnOnce(&mut Session) -> T + Send + 'static,
    ) -> T {
        self.worker
            .submit(f)
            .unwrap()
            .recv_timeout(Duration::from_secs(15))
            .unwrap()
    }

    fn ctrl(&mut self, letter: &str) -> bool {
        let key = shortcut(
            &Logical::Character(letter.into()),
            ModifiersState::CONTROL,
            false,
        )
        .unwrap();
        self.dispatch(Input::Key(key))
    }

    fn press(&mut self, key: NamedKey) {
        self.key(modal(&Logical::Named(key), false, false).unwrap());
    }

    fn navigate(&mut self, key: NamedKey, ctrl: bool) {
        let cmd = controls::movement(&Logical::Named(key), ctrl).unwrap();
        self.ui.navigate_source(cmd, false, &mut self.text).unwrap();
        self.paint();
    }

    fn read(&mut self, reader: &mut Reader, status: Option<&str>) -> TreeUpdate {
        reader.read(&self.ui, &mut self.text, status)
    }

    fn invoke(&self, context: InputContext, chord: Shortcut) -> Invocation {
        self.session(move |s| {
            let menu = s.controls(Platform::Windows).unwrap();
            s.invoke(menu.shortcut(chord, context).unwrap()).unwrap()
        })
    }

    fn type_key(&mut self, letter: &str, modifiers: ModifiersState) {
        let key = crate::typing::key(
            &Logical::Character(letter.into()),
            Some(letter),
            modifiers,
            false,
            false,
        )
        .unwrap()
        .unwrap();
        let request = self
            .ui
            .typing_request(&key, Duration::ZERO, &mut self.text)
            .unwrap();
        assert!(!self.send(Request::Type(Box::new(request))));
    }
}

// The fixture supplies a requested local run. Opening the file never starts it.
fn scripted_edit(v: &mut View, reader: &mut Reader) -> ReviewId {
    assert!(!v.ctrl("a"));
    assert_eq!(v.ui.source_position().unwrap().selection(), 0..EDITED.len());
    let (id, started) = v.session(|s| {
        let tab = s.tab(s.active_tab().unwrap()).unwrap();
        let range = tab.view().anchor..tab.view().cursor;
        assert_eq!(range, 0..EDITED.len());
        let request = Call {
            id: 1,
            document: tab.id(),
            revision: tab.revision(),
            range,
            bytes: PROPOSED.len(),
        };
        let script = Scripted::new([
            Part::Text("untrusted partial".into()),
            Part::ProposeEdit(request),
            Part::Replacement(PROPOSED.into()),
            Part::Complete,
            Part::Complete,
        ]);
        let id = s
            .start_review(
                &tab,
                "Revise the first and last lines",
                script,
                Limits::default(),
            )
            .unwrap();
        (id, s.review_status(id).unwrap())
    });
    reader.follow(&v.ui, started);
    for _ in 0..8 {
        let status = v.session(move |s| {
            s.advance_review(id).unwrap();
            s.review_status(id).unwrap()
        });
        let changed = reader.observe(status);
        if status.state == State::Reviewing {
            assert!(changed);
            v.read(reader, Some("Proposal ready"));
            return id;
        }
        assert_eq!(status.state, State::Running);
        assert!(!changed);
    }
    panic!("script never reached review");
}

fn show_review(v: &mut View, reader: &mut Reader, id: ReviewId) -> (Review, ReviewDiff) {
    let show = Shortcut::new(ControlKey::Letter('R')).ctrl().shift();
    let Invocation::Review(panel) = v.invoke(InputContext::Editor, show) else {
        panic!()
    };
    assert_eq!(panel.id, id);
    let review = reader.review(&v.ui, &panel).unwrap();
    let tree = review.tree();
    let heading = focus(tree);
    assert_eq!(heading.role(), Role::Dialog);
    assert!(heading.is_modal());
    let [before, after] = heading.children() else {
        panic!()
    };
    for (side, label, expected) in [
        (*before, "Original", EDITED),
        (*after, "Proposed", PROPOSED),
    ] {
        let side = node(tree, side);
        assert_eq!(side.label(), Some(label));
        assert_eq!(side.value(), Some(expected));
        assert!(side.live().is_none());
    }
    // Present the exact comparison before transferring command focus.
    let target = panel.focus_target();
    v.ui.set_active(false);
    assert!(v.ui.capture(Input::Key(Key::Save)).is_err());
    v.session(move |s| s.focus_review(target).unwrap());
    (review, panel.diff.unwrap())
}

fn ask(v: &View, review: &mut Review) -> ApprovalPrompt {
    let chord = Shortcut::new(ControlKey::Enter).ctrl();
    let Invocation::Approval(prompt) = v.invoke(InputContext::Review, chord) else {
        panic!()
    };
    review.ask(prompt.proposal()).unwrap();
    assert_eq!(focus(review.tree()).label(), Some("Cancel"));
    assert_eq!(review.decision(Key::Enter, true), None);
    prompt
}

fn review_edit(v: &mut View, reader: &mut Reader, path: &Path) {
    let id = scripted_edit(v, reader);
    let (mut review, diff) = show_review(v, reader, id);
    let dialog = review.tree().focus;
    let next = Shortcut::new(ControlKey::F7);
    let rows = diff.rows();
    for (key, index, old, new) in [
        (next, 0, "cafe\u{301} mode!\r\n", "first\r\n"),
        (next, 2, "last\r\n", "final\r\n"),
        (next.shift(), 0, "cafe\u{301} mode!\r\n", "first\r\n"),
    ] {
        let Invocation::Change(change) = v.invoke(InputContext::Review, key) else {
            panic!()
        };
        assert_eq!(change.review, id);
        assert_eq!(change.proposal, diff.id());
        assert_eq!(change.total, 2);
        assert_eq!(change.rows, index..index + 1);
        let row = &rows[change.rows.start];
        assert_eq!(row.before.unwrap().text, old);
        assert_eq!(row.after.unwrap().text, new);
    }
    let stale = ask(v, &mut review);
    assert_eq!(review.decision(Key::Escape, false), Some(false));
    v.session(|s| s.leave_review());
    v.ui.set_active(true);
    v.paint();
    let (mut review, _) = show_review(v, reader, id);
    assert_eq!(review.tree().focus, dialog);
    v.session(move |s| {
        assert!(stale.confirm(s).is_err());
        assert_eq!(s.file(id.document).unwrap().document().text(), EDITED);
    });
    let prompt = ask(v, &mut review);
    assert_eq!(review.decision(Key::Tab, false), None);
    assert_eq!(focus(review.tree()).label(), Some("Apply edit"));
    assert_eq!(review.decision(Key::Enter, false), Some(true));
    assert_eq!(review.decision(Key::Enter, false), None);
    let (input, status) = v.session(move |s| {
        prompt.confirm(s).unwrap();
        assert_eq!(s.file(id.document).unwrap().document().text(), PROPOSED);
        assert!(s.inspect(0).unwrap().is_some_and(|p| p.text() == PROPOSED));
        (s.source_input(), s.review_status(id).unwrap())
    });
    assert_eq!(status.state, State::Accepted);
    assert!(reader.observe(status));
    v.ui.set_source(input.prepare_editor().unwrap());
    v.ui.set_active(true);
    v.paint();
    v.read(reader, Some("Proposal accepted"));
    assert_eq!(fs::read(path).unwrap(), EDITED.as_bytes());
    v.type_key("z", ModifiersState::CONTROL);
    assert_eq!(v.ui.source_row(0).unwrap().text, Some("cafe\u{301} mode!"));
    v.type_key("y", ModifiersState::CONTROL);
    assert_eq!(v.ui.source_row(0).unwrap().text, Some("first"));
}

fn read_document(v: &mut View, reader: &mut Reader) {
    let tree = v.read(reader, None);
    let editor = focus(&tree);
    assert_eq!(editor.role(), Role::MultilineTextInput);
    let rows = editor.children();
    let value: String = rows
        .iter()
        .map(|id| node(&tree, *id).value().unwrap())
        .collect();
    assert_eq!(value, ORIGINAL);
    let first = node(&tree, rows[0]);
    assert_eq!(first.value(), Some("cafe\u{301} mode\r\n"));
    assert_eq!(first.character_lengths(), &[1, 1, 1, 3, 1, 1, 1, 1, 1, 2]);
    assert_eq!(first.word_starts(), &[0, 5]);
    let position = |v: &mut View, reader: &mut Reader| {
        let t = v.read(reader, None);
        assert_eq!(t.focus, tree.focus);
        focus(&t).text_selection().unwrap().focus
    };
    for index in 1..=4 {
        v.navigate(N::ArrowRight, false);
        let p = position(v, reader);
        assert_eq!((p.node, p.character_index), (rows[0], index));
    }
    assert_eq!(v.ui.source_position().unwrap().cursor, "cafe\u{301}".len());
    v.navigate(N::Home, false);
    v.navigate(N::ArrowRight, true);
    assert_eq!(position(v, reader).character_index, 4);
    v.navigate(N::ArrowRight, true);
    assert_eq!(position(v, reader).character_index, 9);
    v.navigate(N::ArrowLeft, true);
    let p = position(v, reader);
    assert_eq!((p.node, p.character_index), (rows[0], 5));
    v.navigate(N::Home, false);
    v.navigate(N::ArrowDown, false);
    assert_eq!(position(v, reader).node, rows[1]);
    assert_eq!(node(&tree, rows[1]).value(), Some("keep\r\n"));
}

#[test]
fn offline_keyboard_project_walkthrough() {
    let fixture = Fixture::new();
    let path = fixture.0.join("src/main.rs");
    fs::create_dir(fixture.0.join("src")).unwrap();
    fs::write(&path, ORIGINAL).unwrap();
    let mut v = View::new(start(&fixture.0).unwrap());
    let mut reader = Reader::default();
    assert_eq!(
        focus(&v.read(&mut reader, Some(""))).role(),
        Role::MultilineTextInput
    );
    assert!(Controls::default().view_key(&mut v.ui, &Logical::Named(N::F8), false));
    v.paint();
    assert!(v.ui.frame().high_contrast());
    assert!(!v.ctrl("o"));
    assert_eq!(
        focus(&v.read(&mut reader, None)).role(),
        Role::ListBoxOption
    );
    v.input_text("src");
    v.press(N::Enter);
    v.input_text("main");
    v.press(N::Enter);
    assert!(v.ui.source_name().unwrap().ends_with("main.rs"));
    read_document(&mut v, &mut reader);
    v.navigate(N::Home, true);
    v.navigate(N::End, false);
    v.type_key("!", ModifiersState::SHIFT);
    assert_eq!(fs::read(&path).unwrap(), ORIGINAL.as_bytes());
    assert!(!v.ctrl("s"));
    v.read(&mut reader, Some("Saved"));
    assert_eq!(fs::read(&path).unwrap(), EDITED.as_bytes());
    review_edit(&mut v, &mut reader, &path);
    assert!(!v.ctrl("w"));
    assert_eq!(
        focus(&v.read(&mut reader, Some(""))).label(),
        Some(r"Cancel, Leave this file open, tab 2, src\main.rs")
    );
    v.press(N::Escape);
    assert!(v.ui.is_typing_view());
    assert_eq!(fs::read(&path).unwrap(), EDITED.as_bytes());
    assert!(!v.ctrl("w"));
    v.press(N::ArrowDown);
    assert_eq!(
        focus(&v.read(&mut reader, None)).label(),
        Some(r"Save, Write file and clear its recovery, tab 2, src\main.rs")
    );
    v.press(N::Enter);
    assert_eq!(fs::read(&path).unwrap(), PROPOSED.as_bytes());
    v.session(|s| assert!(s.inspect(0).unwrap().is_none()));
    assert_eq!(v.ui.source_name(), Some(NAME));
    assert!(v.ctrl("w"));
    assert_eq!(fs::read(fixture.0.join(NAME)).unwrap(), BEFORE.as_bytes());
}
