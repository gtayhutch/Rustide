use super::*;
use crate::planning::{CheckState, Stage};
use crate::workspace::{Anchor, RecoveryWorker};
use std::path::PathBuf;
use std::sync::atomic::{AtomicU64, Ordering};

// Independent v1 payload with one in-progress task and two boolean checks.
const V1: &[u8] = b"\x01\0\x01\0T\x01\0G\x02\0\x02\0\x01\0A\0\x01\0B\x01\0\0\0\0";

struct Store {
    parent: PathBuf,
    project: PathBuf,
    home: PathBuf,
    root: PathBuf,
}

impl Store {
    fn new() -> Self {
        static NEXT: AtomicU64 = AtomicU64::new(0);
        let temp = std::env::temp_dir();
        #[cfg(unix)]
        let temp = temp.canonicalize().unwrap();
        let parent = temp.join(format!(
            "rustide-plans-{}-{}",
            std::process::id(),
            NEXT.fetch_add(1, Ordering::Relaxed)
        ));
        fs::create_dir(&parent).unwrap();
        let home = parent.join("private");
        let project = parent.join("workspace");
        let builder = &mut fs::DirBuilder::new();
        #[cfg(unix)]
        {
            use std::os::unix::fs::DirBuilderExt;
            builder.mode(0o700);
        }
        builder.create(&home).unwrap();
        fs::create_dir(&project).unwrap();
        RecoveryWorker::start(&project, &home)
            .unwrap()
            .shutdown()
            .unwrap();
        let root = fs::read_dir(&home).unwrap().next().unwrap().unwrap().path();
        Self {
            parent,
            home,
            project,
            root,
        }
    }

    fn journal(&self) -> RecoveryJournal {
        let project = Anchor::open(&self.project).unwrap();
        RecoveryJournal::open(&self.root)
            .unwrap()
            .bind_home(Anchor::open(&self.home).unwrap(), project.id)
            .unwrap()
    }

    fn install(&self, version: u8, payload: &[u8]) -> Vec<u8> {
        let binding = self.journal().plan_binding().unwrap();
        let path = self.root.join(NAMES[0]);
        let mut file = journal_file(&path, true).unwrap();
        let id = named_id(&path, &file).unwrap().encoded();
        let mut image = binding.prepare(id, 0, 1, version, payload);
        image.bytes[0] = COMMITTED;
        write_synced(&mut file, &image.bytes).unwrap();
        image.bytes
    }
}

impl Drop for Store {
    fn drop(&mut self) {
        fs::remove_dir_all(&self.parent).unwrap();
    }
}

#[test]
fn every_unpublished_migration_prefix_is_inert() {
    let binding = Binding {
        project: [1; 16],
        store: [2; 16],
    };
    let tasks = codec::decode(V1, 1, binding.store).unwrap();
    let payload = codec::encode(&tasks).unwrap();
    let complete = binding.prepare([3; 16], 1, 2, CURRENT, &payload);
    for len in 0..=complete.bytes.len() {
        let partial = Image {
            id: complete.id,
            bytes: complete.bytes[..len].to_vec(),
        };
        assert!(binding.inspect(1, &partial).unwrap().is_none());
    }
}

#[test]
fn an_interrupted_migration_keeps_the_original_and_requires_an_explicit_retry() {
    let dir = Store::new();
    let original = dir.install(1, V1);
    let mut journal = dir.journal();
    let mut preview = journal.read_plan().unwrap();
    let task = preview.tasks()[0].id();
    assert!(matches!(
        preview.task_mut(task),
        Err(PlanError::MigrationRequired)
    ));
    // Include an empty target, partial header, partial payload and a complete
    // synchronized image whose commit marker was never written.
    for count in [0, 1, 15, 75, usize::MAX] {
        let error = journal.publish_with(&mut preview, |file, bytes| {
            write_synced(file, &bytes[..count.min(bytes.len())])?;
            Err(io::Error::other("injected migration failure").into())
        });
        assert!(matches!(error, Err(PlanError::Storage(FileError::Io(_)))));
        assert!(preview.needs_migration());
        assert_eq!(preview.generation(), 1);
        assert!(matches!(journal.publish_plan(&mut preview), Err(Stale)));
        drop(journal);
        let partial = fs::read(dir.root.join(NAMES[1])).unwrap();
        journal = dir.journal();
        preview = journal.read_plan().unwrap();
        assert!(preview.needs_migration() && preview.has_interrupted_write());
        assert_eq!(preview.task(task).unwrap().title(), "T");
        assert_eq!(fs::read(dir.root.join(NAMES[0])).unwrap(), original);
        assert_eq!(fs::read(dir.root.join(NAMES[1])).unwrap(), partial);
    }
    drop(journal);
    let mut worker = RecoveryWorker::start(&dir.project, &dir.home).unwrap();
    worker
        .submit(move |s| {
            let mut plan = s.plan().unwrap();
            assert!(matches!(
                s.save_plan(&mut plan),
                Err(PlanError::MigrationRequired)
            ));
            assert!(matches!(
                s.recover_plan(&mut plan),
                Err(PlanError::MigrationRequired)
            ));
            s.migrate_plan(&mut plan).unwrap();
            assert!(!plan.needs_migration() && !plan.has_interrupted_write());
            assert!(s.migrate_plan(&mut plan).is_err());
            assert!(matches!(s.migrate_plan(&mut preview), Err(Stale)));
        })
        .unwrap()
        .recv()
        .unwrap();
    worker.shutdown().unwrap();
    assert_eq!(fs::read(dir.root.join(NAMES[0])).unwrap(), original);
    let loaded = dir.journal().read_plan().unwrap();
    assert_eq!(loaded.generation(), 2);
    let card = loaded.task(task).unwrap();
    assert_eq!(card.stage(), Stage::InProgress);
    assert_eq!(card.checks()[0].state(), &CheckState::Pending);
    assert_eq!(card.checks()[1].state(), &CheckState::Verified);
}

#[test]
fn refuse_unknown_or_corrupt_committed_data_without_rewriting_it() {
    let dir = Store::new();
    let original = dir.install(99, V1);
    let mut journal = dir.journal();
    assert!(matches!(
        journal.read_plan(),
        Err(PlanError::UnsupportedVersion)
    ));
    let path = dir.root.join(NAMES[0]);
    assert_eq!(fs::read(&path).unwrap(), original);
    let mut altered = original;
    altered[1 + MAGIC.len()] = CURRENT;
    fs::write(&path, &altered).unwrap();
    assert!(matches!(journal.read_plan(), Err(Damaged)));
    assert_eq!(fs::read(path).unwrap(), altered);
    assert!(!dir.root.join(NAMES[1]).exists());
}

#[test]
fn interrupted_current_save_preserves_the_committed_plan_and_unsaved_work() {
    let dir = Store::new();
    let mut journal = dir.journal();
    let mut plan = journal.read_plan().unwrap();
    let task = plan.create("Original", "Keep").unwrap();
    journal.publish_plan(&mut plan).unwrap();
    plan.task_mut(task).unwrap().rename("Working copy").unwrap();
    let error = journal.publish_with(&mut plan, |file, bytes| {
        write_synced(file, &bytes[..bytes.len() - 1])
    });
    assert!(matches!(error, Err(Stale)));
    assert_eq!(plan.task(task).unwrap().title(), "Working copy");
    drop(journal);

    let mut worker = RecoveryWorker::start(&dir.project, &dir.home).unwrap();
    worker
        .submit(move |s| {
            let mut restored = s.plan().unwrap();
            assert!(restored.has_interrupted_write());
            assert!(matches!(
                s.save_plan(&mut restored),
                Err(PlanError::RecoveryRequired)
            ));
            assert!(matches!(
                restored.task_mut(task),
                Err(PlanError::RecoveryRequired)
            ));
            s.recover_plan(&mut restored).unwrap();
            assert!(s.recover_plan(&mut restored).is_err());
            let current = s.plan().unwrap();
            assert!(!current.has_interrupted_write());
            assert_eq!(current.task(task).unwrap().title(), "Original");
        })
        .unwrap()
        .recv()
        .unwrap();
    worker.shutdown().unwrap();
}
