//! Separate waiting for a due checkpoint from successful navigation work.
use super::*;
use crate::workspace::performance::report;
use crate::workspace::recovery::probe::{
    begin_checkpoint, checkpoint_times, consumed, profile_navigation,
};

#[test]
fn four_busy_tabs_navigation_profile() {
    let _exclusive = EXCLUSIVE.lock().unwrap_or_else(|e| e.into_inner());
    // The release timing run also runs on the Apple Silicon editor job.
    if cfg!(debug_assertions) {
        assert!(
            std::env::var_os("RUSTIDE_EDITOR_BUDGETS").is_none(),
            "measure release builds only"
        );
        measure(1);
        return;
    }
    let samples: [_; 5] = std::array::from_fn(|i| measure(i + 1));
    report("busy_navigation", samples.map(|s| s.navigation), 10, 12);
    report("busy_round_trip", samples.map(|s| s.round_trip), 110, 180);
    report("busy_first_sync", samples.map(|s| s.first_sync), 110, 180);
    report(
        "busy_all_protected",
        samples.map(|s| s.all_protected),
        160,
        240,
    );
}

#[derive(Clone, Copy)]
struct Timing {
    navigation: Duration,
    round_trip: Duration,
    first_sync: Duration,
    all_protected: Duration,
}

fn measure(sample: usize) -> Timing {
    let (root, project, home) = workspace_fixture("navigation-profile");
    for slot in 0..RECOVERY_SLOTS {
        fs::write(project.join(slot.to_string()), original(slot)).unwrap();
    }
    let mut worker = RecoveryWorker::start(&project, &home).unwrap();
    let (event, events) = sync_channel(3);
    let (resume, wait) = sync_channel(1);
    let (ids, results, ticket, due) = worker
        .submit(move |s| {
            let (ids, results, ticket) = prime(s);
            arm(Phase::Validate(1), event, wait);
            begin_checkpoint();
            (ids, results, ticket, expire(s))
        })
        .unwrap()
        .recv_timeout(TIMEOUT)
        .unwrap();
    let id = ids[0];
    let host = Host::new(&mut worker);
    let paused = events.recv_timeout(TIMEOUT).unwrap();
    let nav = overlap::Navigation { results, row: 0 };
    let submitted = Instant::now();
    let reply = host
        .submit(move |s| {
            let before = s.file(id).unwrap();
            let identity = (before.file_id(), before.document().revision());
            let (hit, stages) = profile_navigation(|| nav.run(s, id).unwrap());
            let after = s.file(id).unwrap();
            assert_eq!(identity, (after.file_id(), after.document().revision()));
            assert_eq!(consumed(), Some(MAX_FILE_BYTES));
            assert!(s.tab(id).unwrap().is_dirty());
            (hit, stages, checkpoint_times())
        })
        .unwrap();
    resume.try_send(()).unwrap();
    let resumed = events.recv_timeout(TIMEOUT).unwrap();
    let synced = events.recv_timeout(TIMEOUT).unwrap();
    let (hit, [opened, read, validated, compared, resolved], checkpoints) =
        reply.recv_timeout(TIMEOUT).unwrap();
    let observed = Instant::now();
    let [
        first_read,
        first_crc,
        first_valid,
        second_read,
        second_header,
        second_crc,
        second_valid,
        encoding,
        payload,
        encoded,
        writing,
        syncing,
    ] = checkpoints;
    assert!(hit.protected);
    assert_eq!(hit.range, MAX_FILE_BYTES - NEEDLE.len()..MAX_FILE_BYTES);
    assert!(ticket.try_take().unwrap().is_none());
    assert!(
        [
            due,
            first_read,
            paused,
            submitted,
            resumed,
            first_crc,
            first_valid,
            second_read,
            second_header,
            second_crc,
            second_valid,
            encoding,
            payload,
            encoded,
            writing,
            syncing,
            synced,
            hit.received,
            hit.start,
            opened,
            read,
            validated,
            compared,
            resolved,
            hit.end,
            observed
        ]
        .is_sorted()
    );
    let all = settle(&host, ids, false, due);
    worker.shutdown().unwrap();
    verify_restart(&project, &home, "3", None);
    fs::remove_dir_all(root).unwrap();
    // Split the wait at submission. The first bank has already been read.
    eprintln!(
        "bank_profile sample={sample} setup_us={} read1_us={} pause_us={} resume_us={} crc1_us={} validate1_us={} prepare2_us={} read2_us={} crc2_us={} validate2_us={} select_us={} payload_us={} crc3_us={} prepare_write_us={} write_us={} sync_all_us={} dispatch_us={} wait_us={}",
        (first_read - due).as_micros(),
        (paused - first_read).as_micros(),
        (submitted - paused).as_micros(),
        (resumed - submitted).as_micros(),
        (first_crc - resumed).as_micros(),
        (first_valid - first_crc).as_micros(),
        (second_read - first_valid).as_micros(),
        (second_header - second_read).as_micros(),
        (second_crc - second_header).as_micros(),
        (second_valid - second_crc).as_micros(),
        (encoding - second_valid).as_micros(),
        (payload - encoding).as_micros(),
        (encoded - payload).as_micros(),
        (writing - encoded).as_micros(),
        (syncing - writing).as_micros(),
        (synced - syncing).as_micros(),
        (hit.start - synced).as_micros(),
        (hit.start - submitted).as_micros(),
    );
    eprintln!(
        "nav_profile sample={sample} sync_us={} wait_us={} open_us={} read_us={} verify_us={} compare_us={} resolve_us={} commit_us={} navigation_us={} round_trip_us={} all_us={}",
        (synced - due).as_micros(),
        (hit.start - submitted).as_micros(),
        (opened - hit.start).as_micros(),
        (read - opened).as_micros(),
        (validated - read).as_micros(),
        (compared - validated).as_micros(),
        (resolved - compared).as_micros(),
        (hit.end - resolved).as_micros(),
        (hit.end - hit.start).as_micros(),
        (observed - submitted).as_micros(),
        (all - due).as_micros()
    );
    Timing {
        navigation: hit.end - hit.start,
        round_trip: observed - submitted,
        first_sync: synced - due,
        all_protected: all - due,
    }
}
