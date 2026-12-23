use super::*;
use crate::typing::project::tests::Fixture;
use std::time::Instant;

#[test]
fn junctions_and_custom_permissions_are_refused_in_place() {
    if std::env::var("RUSTIDE_TEST_PREFLIGHT").as_deref() != Ok("1") {
        return;
    }
    let fixture = Fixture::new();
    let host = Storage::open(&fixture.0).unwrap();
    let dir = host
        .private_home()
        .unwrap()
        .join(format!("workspace-{:032x}", 0));
    fs::create_dir(&dir).unwrap();
    for name in ["journal", "attempts", "outcomes", "plan-a", "plan-b"] {
        fs::write(dir.join(name), b"private").unwrap();
    }
    let sample = fixture.0.join(super::super::NAME);
    host.check_replacement(&sample).unwrap();
    host.private_home().unwrap();
    // Test setup only. Manufacture metadata that std cannot create. No
    // fixture path becomes program text and the shell supplies no verdict.
    let setup = r#"
        $ErrorActionPreference='Stop'
        $env:PSModulePath = [IO.Path]::Combine($PSHOME, 'Modules')
        $project=$env:RUSTIDE_SAMPLE
        $store=$env:RUSTIDE_STORE
        $null=New-Item -ItemType Junction -Path (Join-Path $project 'redirect') -Target $store
        foreach ($item in 'journal','attempts','outcomes','plan-a','plan-b','practice.txt'){
            $base=if($item -eq 'practice.txt'){$project}else{$store}
            $file=[IO.FileInfo]::new((Join-Path $base $item))
            $acl=[IO.FileSystemAclExtensions]::GetAccessControl($file)
            if($item -in 'journal','practice.txt'){
                $acl.SetAccessRuleProtection($true,$true)
            }else{
                $owner=$acl.GetOwner([Security.Principal.SecurityIdentifier])
                $acl.AddAccessRule([Security.AccessControl.FileSystemAccessRule]::new($owner,'Read','Allow'))
            }
            [IO.FileSystemAclExtensions]::SetAccessControl($file,$acl)
        }
    "#;
    let result = std::process::Command::new(r"C:\Program Files\PowerShell\7\pwsh.exe")
        .args([
            "-NoLogo",
            "-NoProfile",
            "-NonInteractive",
            "-Command",
            setup,
        ])
        .env("RUSTIDE_SAMPLE", &fixture.0)
        .env("RUSTIDE_STORE", &dir)
        .output()
        .unwrap();
    assert!(result.status.success() && result.stderr.is_empty());
    let redirected = fixture.0.join("redirect");
    assert!(recovery(&redirected).is_err());
    assert!(replacement(&redirected.join("journal")).is_err());
    assert!(!dir.join("Rustide-Recovery-v1").exists());
    fs::remove_dir(redirected).unwrap();
    let before = Policy::read(&inspect(&sample, false).unwrap()).unwrap();
    assert!(host.check_replacement(&sample).is_err());
    assert!(before == Policy::read(&inspect(&sample, false).unwrap()).unwrap());
    // Isolate each malformed file so no earlier refusal can mask it.
    for name in ["journal", "attempts", "outcomes", "plan-a", "plan-b"] {
        let path = dir.join(name);
        let before = Policy::read(&inspect(&path, false).unwrap()).unwrap();
        assert!(private(&path, &process_user().unwrap().unwrap(), false, false).is_err());
        assert!(host.private_home().is_err());
        assert!(before == Policy::read(&inspect(&path, false).unwrap()).unwrap());
        assert_eq!(fs::read(&path).unwrap(), b"private");
        fs::remove_file(path).unwrap();
    }
    host.private_home().unwrap();
    assert_eq!(fs::read_dir(&fixture.0).unwrap().count(), 1);
}

#[test]
fn reject_aliases_and_incomplete_stream_records() {
    for name in [
        "",
        ".",
        "..",
        "dir.",
        "dir ",
        "NUL.txt",
        "lpt²",
        "com1 .txt",
        "a:b",
        "dir/child",
        r"a\b",
        "ALIAS~1",
        "short~12.txt",
        "a\0b",
        "e\nf",
    ] {
        assert!(!valid_part(name));
    }
    for path in [
        r"\\host\dir",
        r"\\?\C:\dir",
        r"C:\a\\b",
        r"C:\a\..\b",
        r"C:/a",
        r"C:bad",
    ] {
        assert!(local(Path::new(path)).is_err());
    }
    let mut record = [0u8; 64];
    record[4] = 14;
    record[8] = 3;
    record[24..38].copy_from_slice(b":\0:\0$\0D\0A\0T\0A\0");
    assert!(default_stream(&record, 3));
    for len in 0..38 {
        assert!(!default_stream(&record[..len], 3));
    }
    for (index, value) in [(0, 40), (4, 12), (8, 4), (23, 255), (24, 0), (37, 1)] {
        let mut other = record;
        other[index] = value;
        assert!(!default_stream(&other, 3));
    }
}

#[test]
fn reject_writable_ancestors_and_never_repair_existing_trees() {
    let fixture = Fixture::new();
    let user = process_user().unwrap().unwrap();
    for (index, mask) in ["0x40", "0x4", "0x40000"].into_iter().enumerate() {
        // The null SID cannot grant any other account access to the sample.
        let parent = fixture.0.join(format!("parent-{index}"));
        let sd = SecurityDescriptor::from_sddl(&format!(
            "O:{user}D:P(A;OICI;FA;;;{user})(A;;{mask};;;S-1-0-0)"
        ))
        .unwrap();
        create_directory(&parent, &sd).unwrap();
        let child = parent.join("child");
        fs::create_dir(&child).unwrap();
        let before = Policy::read(&inspect(&parent, true).unwrap()).unwrap();
        assert!(before.trusted_parent(&user, false).is_err());
        for dir in [&parent, &child] {
            assert!(recovery(dir).is_err());
            assert!(!dir.join("Rustide-Recovery-v1").exists());
        }
        assert!(before == Policy::read(&inspect(&parent, true).unwrap()).unwrap());
    }
    let existing = fixture.0.join("Rustide-Recovery-v1");
    fs::create_dir(&existing).unwrap();
    let before = Policy::read(&inspect(&existing, true).unwrap()).unwrap();
    assert!(recovery(&fixture.0).is_err());
    assert!(before == Policy::read(&inspect(&existing, true).unwrap()).unwrap());
}

#[test]
fn inherited_rules_from_a_different_folder_fail_the_sibling_check() {
    let fixture = Fixture::new();
    let user = process_user().unwrap().unwrap();
    // Make the two inheritance policies distinct even on a private test profile.
    // The additional grant to the null SID cannot grant access to an account.
    let source = fixture.0.join("source");
    let source_sd = SecurityDescriptor::from_sddl(&format!(
        "O:{user}D:PAI(A;OICI;FA;;;{user})(A;OICI;FR;;;S-1-0-0)"
    ))
    .unwrap();
    create_directory(&source, &source_sd).unwrap();
    let dir = fixture.0.join("private");
    let sd = SecurityDescriptor::from_sddl(&format!("O:{user}D:PAI(A;OICI;FA;;;{user})")).unwrap();
    create_directory(&dir, &sd).unwrap();
    let path = source.join("sample");
    fs::write(&path, b"before").unwrap();
    replacement(&path).unwrap();
    // Windows can reclassify rules as explicit during a move. Exercise the
    // sibling comparison while the source rules are still known to be inherited.
    let original = Policy::read(&inspect(&path, false).unwrap()).unwrap();
    original.inherited().unwrap();
    check_sibling(&source, &original).unwrap();
    assert!(check_sibling(&dir, &original).is_err());
    assert_eq!(fs::read_dir(&dir).unwrap().count(), 0);
    let moved = dir.join("moved");
    fs::rename(&path, &moved).unwrap();
    assert!(replacement(&moved).is_err());
    assert_eq!(fs::read(&moved).unwrap(), b"before");
    fs::rename(&moved, &path).unwrap();
    replacement(&path).unwrap();
}

#[test]
fn private_storage_respects_exact_entry_names_and_limits() {
    let fixture = Fixture::new();
    let home = recovery(&fixture.0).unwrap();
    let store = home.join(format!("workspace-{:032x}", 0));
    fs::create_dir(&store).unwrap();
    for name in [
        "journal", "0a", "0b", "1a", "1b", "2a", "2b", "3a", "3b", "attempts", "outcomes",
        "plan-a", "plan-b",
    ] {
        fs::write(store.join(name), b"").unwrap();
        recovery(&fixture.0).unwrap();
    }
    fs::remove_file(store.join("outcomes")).unwrap();
    fs::remove_file(store.join("plan-b")).unwrap();
    for name in [
        "attempts.bak",
        "outcomes.bak",
        "Outcomes",
        "plan-c",
        "plan-a.bak",
        "Plan-b",
    ] {
        fs::write(store.join(name), b"").unwrap();
        assert!(recovery(&fixture.0).is_err());
        fs::remove_file(store.join(name)).unwrap();
    }
    for i in 1..=255 {
        fs::create_dir(home.join(format!("workspace-{i:032x}"))).unwrap();
    }
    recovery(&fixture.0).unwrap();
    fs::create_dir(home.join(format!("workspace-{:032x}", 256))).unwrap();
    assert!(recovery(&fixture.0).is_err());
}

#[test]
#[ignore = "explicit native release measurement on a disposable NTFS tree"]
fn measure_verification() {
    fn measure(label: &str, n: usize, mut f: impl FnMut()) {
        f();
        let mut samples = Vec::new();
        for _ in 0..n {
            let start = Instant::now();
            f();
            samples.push(start.elapsed().as_micros());
        }
        samples.sort_unstable();
        println!(
            "{label} n={n} median_us={} max_us={}",
            samples[n / 2],
            samples[n - 1]
        );
    }
    let fixture = Fixture::new();
    let host = Storage::open(&fixture.0).unwrap();
    let file = fixture.0.join(super::super::NAME);
    fs::write(&file, vec![b'a'; 65536]).unwrap();
    let home = host.private_home().unwrap();
    measure("two_replacement_checks", 7, || {
        host.check_replacement(&file).unwrap();
        host.check_replacement(&file).unwrap();
    });
    measure("empty", 7, || {
        host.private_home().unwrap();
    });
    for i in 0..256 {
        let dir = home.join(format!("workspace-{i:032x}"));
        fs::create_dir(&dir).unwrap();
        for name in [
            "journal", "0a", "0b", "1a", "1b", "2a", "2b", "3a", "3b", "attempts", "outcomes",
            "plan-a", "plan-b",
        ] {
            fs::write(dir.join(name), b"").unwrap();
        }
        if i == 0 {
            measure("one_store", 7, || {
                host.private_home().unwrap();
            });
        }
    }
    measure("full", 3, || {
        host.private_home().unwrap();
    });
}
