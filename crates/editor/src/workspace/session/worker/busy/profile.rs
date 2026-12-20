//! Separate waiting for a due checkpoint from successful navigation work.
use super::*;
use crate::workspace::recovery::probe::{consumed, profile_navigation};

#[test]
fn four_busy_tabs_navigation_profile() {
    let _exclusive = EXCLUSIVE.lock().unwrap_or_else(|e| e.into_inner());
    // The release timing run also runs on the Apple Silicon editor job.
    let samples = if cfg!(debug_assertions) { 1 } else { 5 };
    for sample in 1..=samples {
        measure(sample);
    }
}

fn measure(sample: usize) {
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
            (hit, stages)
        })
        .unwrap();
    resume.try_send(()).unwrap();
    let resumed = events.recv_timeout(TIMEOUT).unwrap();
    let synced = events.recv_timeout(TIMEOUT).unwrap();
    let (hit, [opened, read, validated, compared, resolved]) = reply.recv_timeout(TIMEOUT).unwrap();
    let observed = Instant::now();
    assert!(hit.protected);
    assert_eq!(hit.range, MAX_FILE_BYTES - NEEDLE.len()..MAX_FILE_BYTES);
    assert!(ticket.try_take().unwrap().is_none());
    assert!(
        [
            due,
            paused,
            submitted,
            resumed,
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
}
