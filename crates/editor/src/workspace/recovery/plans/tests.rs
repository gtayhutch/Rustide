use super::*;
use crate::compose::ServiceId;
use crate::planning::{CheckState, MindMap, MoveKey, MoveResult, ServiceOwner, Stage};
use crate::workspace::{Anchor, RecoveryWorker};
use std::path::PathBuf;
use std::sync::atomic::{AtomicU64, Ordering};

// Independent v1 payload with one in-progress task and two boolean checks.
const V1: &[u8] = b"\x01\0\x01\0T\x01\0G\x02\0\x02\0\x01\0A\0\x01\0B\x01\0\0\0\0";

// Independent v2 fixture. A and C are in progress, B is in Backlog and D is Done.
fn v2() -> Vec<u8> {
    let mut payload = 4u16.to_le_bytes().to_vec();
    for (i, stage) in [2, 0, 2, 4].into_iter().enumerate() {
        payload.extend((11 + i as u64).to_le_bytes());
        let mut task = V1[2..].to_vec();
        task[2] = b'A' + i as u8;
        task[6] = stage;
        payload.extend(task);
    }
    payload
}

fn v3() -> Vec<u8> {
    let mut payload = v2();
    // B, C, A, D. The two cards in progress are deliberately reversed.
    payload.extend([1, 2, 0, 3]);
    payload
}

// Independent v4 fixture. A note points to the node bound to card A.
fn v4() -> Vec<u8> {
    let board = v3();
    let mut payload = (board.len() as u32).to_le_bytes().to_vec();
    payload.extend(board);
    payload.extend(2u16.to_le_bytes());
    for n in [-8i32, 12, 0, 0] {
        payload.extend(n.to_le_bytes());
    }
    payload.extend(40u64.to_le_bytes());
    payload.extend([0, 1, 0, b'N', 0, 0]);
    payload.extend(41u64.to_le_bytes());
    payload.push(1);
    payload.extend(1u64.to_le_bytes());
    payload.extend(11u64.to_le_bytes());
    payload.extend(1u16.to_le_bytes());
    payload.extend(40u64.to_le_bytes());
    payload.extend(41u64.to_le_bytes());
    payload.extend([1, 0, b'L']);
    payload
}

// Independent v5 fixture. The annotation has no position and one note.
fn v5() -> Vec<u8> {
    let board_and_map = v4();
    let mut payload = (board_and_map.len() as u32).to_le_bytes().to_vec();
    payload.extend(board_and_map);
    payload.extend(b"\x01\0\x0c\0compose.yaml\x03\0api\0\x04\0keep");
    payload
}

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
    let legacy = codec::decode(V1, 1, binding.store).unwrap();
    let payload = codec::encode(
        &legacy.tasks,
        &legacy.order,
        &legacy.map,
        &legacy.annotations,
        &legacy.service_links,
        binding.store,
    )
    .unwrap();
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
fn v2_migration_retries_after_a_torn_order_and_preserves_ids_across_reordering() {
    let dir = Store::new();
    let original = dir.install(2, &v2());
    let source = dir.root.join(NAMES[0]);
    let target = dir.root.join(NAMES[1]);
    let mut journal = dir.journal();
    let mut preview = journal.read_plan().unwrap();
    let ids = preview.tasks().iter().map(Task::id).collect::<Vec<_>>();
    let initial = [ids[1], ids[0], ids[2], ids[3]];
    assert_eq!(preview.order, initial);
    assert!(preview.needs_migration());
    assert!(matches!(
        preview.focus_card(ids[0]),
        Err(PlanError::MigrationRequired)
    ));
    assert_eq!(fs::read(&source).unwrap(), original);
    assert!(!target.exists());

    // Stop after two of the four order bytes, before the CRC or commit.
    let epoch = preview.board_epoch.clone();
    let result = journal.publish_with(&mut preview, |file, bytes| {
        // The board follows the v4 and v3 section lengths.
        let start = OVERHEAD - 4 + 8 + v2().len();
        write_synced(file, &bytes[..start + 2])?;
        Err(io::Error::other("interrupted order write").into())
    });
    assert!(matches!(result, Err(PlanError::Storage(FileError::Io(_)))));
    assert!(Arc::ptr_eq(&preview.board_epoch, &epoch));
    assert_eq!(preview.generation(), 1);
    drop(journal);
    let partial = fs::read(&target).unwrap();
    let mut worker = RecoveryWorker::start(&dir.project, &dir.home).unwrap();
    worker
        .submit(move |s| {
            let mut plan = s.plan().unwrap();
            assert_eq!(plan.order, initial);
            assert!(plan.needs_migration() && plan.has_interrupted_write());
            assert!(matches!(
                s.save_plan(&mut plan),
                Err(PlanError::MigrationRequired)
            ));
            assert!(matches!(
                s.recover_plan(&mut plan),
                Err(PlanError::MigrationRequired)
            ));
            assert_eq!(fs::read(&target).unwrap(), partial);
            let epoch = plan.board_epoch.clone();
            s.migrate_plan(&mut plan).unwrap();
            assert!(!Arc::ptr_eq(&plan.board_epoch, &epoch));
            assert_eq!(plan.generation(), 2);
            assert!(!plan.needs_migration() && !plan.has_interrupted_write());
        })
        .unwrap()
        .recv()
        .unwrap();
    worker.shutdown().unwrap();
    assert_eq!(fs::read(&source).unwrap(), original);

    let mut journal = dir.journal();
    let mut current = journal.read_plan().unwrap();
    assert_eq!(current.order, initial);
    // Change only the two positions within InProgress.
    let down = current.focus_card(ids[0]).unwrap().key(MoveKey::Down);
    assert!(matches!(current.move_card(down), Ok(MoveResult::Moved(_))));
    let epoch = current.board_epoch.clone();
    journal.publish_plan(&mut current).unwrap();
    assert!(!Arc::ptr_eq(&current.board_epoch, &epoch));
    drop(journal);
    let restored = dir.journal().read_plan().unwrap();
    assert_eq!(restored.generation(), 3);
    assert_eq!(restored.order, [ids[1], ids[2], ids[0], ids[3]]);
    assert!(restored.tasks() == preview.tasks());
}

#[test]
fn interrupted_v3_migration_keeps_the_exact_board_until_confirmed_on_a_fresh_worker() {
    let dir = Store::new();
    let original = dir.install(3, &v3());
    let source = dir.root.join(NAMES[0]);
    let target = dir.root.join(NAMES[1]);
    let mut journal = dir.journal();
    let mut preview = journal.read_plan().unwrap();
    let ids = preview.tasks().iter().map(Task::id).collect::<Vec<_>>();
    let expected = [ids[1], ids[2], ids[0], ids[3]];
    assert_eq!(preview.order, expected);
    assert!(preview.needs_migration());
    assert!(preview.map == MindMap::default());
    assert!(!target.exists());
    // Leave the last byte of the empty map, annotation and link counts, and CRC unwritten.
    let error = journal.publish_with(&mut preview, |file, bytes| {
        write_synced(file, &bytes[..bytes.len() - 9])?;
        Err(io::Error::other("interrupted map migration").into())
    });
    assert!(matches!(error, Err(PlanError::Storage(FileError::Io(_)))));
    assert_eq!(preview.generation(), 1);
    drop(journal);

    let partial = fs::read(&target).unwrap();
    let mut worker = RecoveryWorker::start(&dir.project, &dir.home).unwrap();
    worker
        .submit(move |s| {
            let mut plan = s.plan().unwrap();
            assert!(plan.needs_migration() && plan.has_interrupted_write());
            assert_eq!(plan.order, expected);
            assert!(matches!(
                s.save_plan(&mut plan),
                Err(PlanError::MigrationRequired)
            ));
            assert!(matches!(
                s.recover_plan(&mut plan),
                Err(PlanError::MigrationRequired)
            ));
            assert_eq!(fs::read(&target).unwrap(), partial);
            s.migrate_plan(&mut plan).unwrap();
            assert_eq!(plan.generation(), 2);
            assert!(!plan.needs_migration() && !plan.has_interrupted_write());
        })
        .unwrap()
        .recv()
        .unwrap();
    worker.shutdown().unwrap();
    assert_eq!(fs::read(&source).unwrap(), original);
    let restored = dir.journal().read_plan().unwrap();
    assert_eq!(restored.origin.version, CURRENT);
    assert_eq!(restored.order, expected);
    assert!(restored.tasks() == preview.tasks());
    assert!(restored.map == MindMap::default());
}

#[test]
fn v4_migration_keeps_the_board_and_map_after_a_torn_annotation_write() {
    let dir = Store::new();
    let bytes = v4();
    let original = dir.install(4, &bytes);
    let mut journal = dir.journal();
    let mut preview = journal.read_plan().unwrap();
    assert!(preview.needs_migration());
    assert!(preview.service_annotations().is_empty());
    assert!(matches!(
        preview.set_service_annotation(Path::new("compose.yaml"), "api", None, "wait"),
        Err(PlanError::MigrationRequired)
    ));
    assert!(!dir.root.join(NAMES[1]).exists());
    // Stop between the two bytes of the empty annotation count.
    let failed = journal.publish_with(&mut preview, |file, image| {
        write_synced(file, &image[..image.len() - 7])?;
        Err(io::Error::other("interrupted annotation migration").into())
    });
    assert!(matches!(failed, Err(PlanError::Storage(FileError::Io(_)))));
    assert_eq!(preview.generation(), 1);
    drop(journal);
    let mut worker = RecoveryWorker::start(&dir.project, &dir.home).unwrap();
    worker
        .submit(|s| {
            let mut p = s.plan().unwrap();
            assert!(p.needs_migration() && p.has_interrupted_write());
            assert!(matches!(
                s.save_plan(&mut p),
                Err(PlanError::MigrationRequired)
            ));
            s.migrate_plan(&mut p).unwrap();
            assert!(!p.needs_migration() && !p.has_interrupted_write());
        })
        .unwrap()
        .recv()
        .unwrap();
    worker.shutdown().unwrap();
    assert_eq!(fs::read(dir.root.join(NAMES[0])).unwrap(), original);
    let migrated = fs::read(dir.root.join(NAMES[1])).unwrap();
    assert_eq!(&migrated[OVERHEAD..migrated.len() - 8], bytes);
    let restored = dir.journal().read_plan().unwrap();
    assert_eq!(restored.generation(), 2);
    assert!(restored.tasks() == preview.tasks());
    assert_eq!(restored.order, preview.order);
    assert!(restored.map == preview.map);
    assert!(restored.service_annotations().is_empty());
}

#[test]
fn a_torn_v5_upgrade_preserves_annotations_and_never_infers_links() {
    let dir = Store::new();
    let bytes = v5();
    let original = dir.install(5, &bytes);
    let mut journal = dir.journal();
    let mut preview = journal.read_plan().unwrap();
    let service = ServiceId::new("compose.yaml", "api").unwrap();
    let owner = ServiceOwner::Task(preview.tasks()[0].id());
    assert!(preview.needs_migration() && preview.service_links().is_empty());
    assert!(preview.service_annotations()[0].id() == &service);
    assert!(matches!(
        preview.link_service(owner, &service),
        Err(PlanError::MigrationRequired)
    ));
    assert!(!dir.root.join(NAMES[1]).exists());
    // Stop after the first byte of the new link count.
    let failed = journal.publish_with(&mut preview, |file, image| {
        write_synced(file, &image[..image.len() - 5])?;
        Err(io::Error::other("interrupted link migration").into())
    });
    assert!(matches!(failed, Err(PlanError::Storage(FileError::Io(_)))));
    drop(journal);
    let mut worker = RecoveryWorker::start(&dir.project, &dir.home).unwrap();
    worker
        .submit(|s| {
            let mut p = s.plan().unwrap();
            assert!(p.needs_migration() && p.has_interrupted_write());
            assert!(matches!(
                s.save_plan(&mut p),
                Err(PlanError::MigrationRequired)
            ));
            assert!(matches!(
                s.recover_plan(&mut p),
                Err(PlanError::MigrationRequired)
            ));
            s.migrate_plan(&mut p).unwrap();
            assert!(!p.needs_migration() && !p.has_interrupted_write());
            assert_eq!(p.generation(), 2);
        })
        .unwrap()
        .recv()
        .unwrap();
    worker.shutdown().unwrap();
    assert_eq!(fs::read(dir.root.join(NAMES[0])).unwrap(), original);
    let migrated = fs::read(dir.root.join(NAMES[1])).unwrap();
    assert_eq!(&migrated[OVERHEAD - 4..migrated.len() - 6], bytes);
    let mut journal = dir.journal();
    let mut current = journal.read_plan().unwrap();
    assert!(current.service_links().is_empty());
    assert!(current.annotations == preview.annotations);
    assert!(current.map == preview.map && current.tasks == preview.tasks);
    assert_eq!(current.order, preview.order);
    current.link_service(owner, &service).unwrap();
    journal.publish_plan(&mut current).unwrap();
    let saved = journal.read_plan().unwrap();
    assert!(saved.service_links()[0].service() == saved.service_annotations()[0].id());
    assert_eq!(saved.service_links()[0].owner(), owner);
}

#[test]
fn a_checksummed_link_cannot_redirect_to_another_card_with_the_same_number() {
    let dir = Store::new();
    let original = dir.install(5, &v5());
    let mut journal = dir.journal();
    let mut preview = journal.read_plan().unwrap();
    let target = dir.root.join(NAMES[1]);
    let mut file = journal_file(&target, true).unwrap();
    let id = named_id(&target, &file).unwrap().encoded();
    let mut bytes = v5();
    bytes.extend([1, 0, 0]);
    bytes.extend(1u64.to_le_bytes());
    bytes.extend(12u64.to_le_bytes()); // Task #1 has creation 11, not 12.
    bytes.extend(b"\x0c\0compose.yaml\x03\0api");
    let mut bad = journal.plan_binding().unwrap().prepare(id, 1, 2, 6, &bytes);
    bad.bytes[0] = COMMITTED;
    write_synced(&mut file, &bad.bytes).unwrap();
    drop(file);
    assert!(matches!(journal.read_plan(), Err(Damaged)));
    assert!(matches!(journal.publish_plan(&mut preview), Err(Damaged)));
    assert_eq!(fs::read(dir.root.join(NAMES[0])).unwrap(), original);
    assert_eq!(fs::read(target).unwrap(), bad.bytes);
}

#[test]
fn malformed_annotations_block_publication_even_with_a_valid_checksum() {
    let dir = Store::new();
    let mut journal = dir.journal();
    let mut draft = journal.read_plan().unwrap();
    let payload = v4();
    let mut bytes = (payload.len() as u32).to_le_bytes().to_vec();
    bytes.extend(payload);
    // One annotation with neither a position nor a note.
    bytes.extend([1, 0, 1, 0, b'p', 1, 0, b's', 0, 0, 0]);
    let path = dir.root.join(NAMES[0]);
    let mut file = journal_file(&path, true).unwrap();
    let id = named_id(&path, &file).unwrap().encoded();
    let mut image = journal.plan_binding().unwrap().prepare(id, 0, 1, 5, &bytes);
    image.bytes[0] = COMMITTED;
    write_synced(&mut file, &image.bytes).unwrap();
    drop(file);
    assert!(matches!(journal.read_plan(), Err(Damaged)));
    assert!(matches!(journal.publish_plan(&mut draft), Err(Damaged)));
    assert_eq!(fs::read(path).unwrap(), image.bytes);
    assert!(!dir.root.join(NAMES[1]).exists());
}

#[test]
fn a_checksummed_map_with_a_missing_endpoint_cannot_replace_a_valid_board() {
    let dir = Store::new();
    let original = dir.install(3, &v3());
    let mut journal = dir.journal();
    let mut preview = journal.read_plan().unwrap();
    let binding = journal.plan_binding().unwrap();
    let target = dir.root.join(NAMES[1]);
    let mut file = journal_file(&target, true).unwrap();
    let id = named_id(&target, &file).unwrap().encoded();
    let board = v3();
    let mut payload = (board.len() as u32).to_le_bytes().to_vec();
    payload.extend(board);
    payload.extend([0, 0, 1, 0]); // No nodes, one directed link.
    payload.extend(1u64.to_le_bytes());
    payload.extend(2u64.to_le_bytes());
    payload.extend([1, 0, b'L']);
    let mut bad = binding.prepare(id, 1, 2, 4, &payload);
    bad.bytes[0] = COMMITTED;
    write_synced(&mut file, &bad.bytes).unwrap();
    drop(file);
    assert!(matches!(journal.read_plan(), Err(Damaged)));
    assert!(matches!(journal.publish_plan(&mut preview), Err(Damaged)));
    assert_eq!(fs::read(dir.root.join(NAMES[0])).unwrap(), original);
    assert_eq!(fs::read(target).unwrap(), bad.bytes);
}

#[test]
fn reject_checksummed_invalid_order_and_oversized_legacy_staging() {
    let dir = Store::new();
    let mut payload = v2();
    payload.extend([1, 2, 2, 3]);
    let original = dir.install(3, &payload);
    assert!(matches!(dir.journal().read_plan(), Err(Damaged)));
    assert_eq!(fs::read(dir.root.join(NAMES[0])).unwrap(), original);
    assert!(!dir.root.join(NAMES[1]).exists());

    let binding = dir.journal().plan_binding().unwrap();
    for version in [1, 2, 3, 4, 5] {
        let mut image = binding.prepare([3; 16], 1, 2, version, &[]);
        image
            .bytes
            .resize(OVERHEAD + codec::payload_limit(version).unwrap() + 1, 0);
        assert!(matches!(binding.inspect(1, &image), Err(Damaged)));
    }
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
