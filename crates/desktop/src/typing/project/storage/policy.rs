//! Parse the self-relative descriptor returned for an open file handle.
//! Accept only simple allow/deny rules. Never skip an unfamiliar trustee.
use super::{ensure, refused};
use std::{fmt::Write, fs::File, io, os::windows::io::AsHandle};
use win_authorization_sys::{ObjectType, SecurityInformation as Info, get_security_info};

const INHERITED: u8 = 0x10;
const INHERIT_ONLY: u8 = 8;
const FULL_CONTROL: u32 = 0x001f_01ff;
const READ_EXECUTE_SYNC: u32 = 0x0012_00a9;
const CREATE_DIRECTORIES: u32 = 4;
const PROTECTED: u16 = 0x1000;

#[derive(PartialEq)]
struct Rule {
    allow: bool,
    flags: u8,
    mask: u32,
    sid: String,
}

#[derive(PartialEq)]
pub(super) struct Policy {
    owner: String,
    group: String,
    control: u16,
    raw_acl: Vec<u8>,
    rules: Vec<Rule>,
}

fn take<const N: usize>(data: &[u8], offset: usize) -> io::Result<[u8; N]> {
    data.get(offset..)
        .and_then(|d| d.first_chunk())
        .copied()
        .ok_or_else(refused)
}

fn sid(data: &[u8]) -> io::Result<(String, usize)> {
    let [revision, count, a, b, c, d, e, f] = take(data, 0)?;
    ensure(revision == 1 && (1..=15).contains(&count))?;
    let authority = u64::from_be_bytes([0, 0, a, b, c, d, e, f]);
    let mut text = format!("S-1-{authority}");
    let mut pos = 8;
    for _ in 0..count {
        let value = u32::from_le_bytes(take(data, pos)?);
        write!(text, "-{value}").map_err(|_| refused())?;
        pos += 4;
    }
    Ok((text, pos))
}

fn acl(data: &[u8]) -> io::Result<(Vec<Rule>, usize)> {
    let [rev, zero, l, h, n, m, r, s] = take(data, 0)?;
    let size = usize::from(u16::from_le_bytes([l, h]));
    let count = usize::from(u16::from_le_bytes([n, m]));
    ensure(matches!(rev, 2 | 4) && [zero, r, s] == [0; 3] && size.is_multiple_of(4) && count > 0)?;
    let mut rules = Vec::new();
    let mut rest = data.get(8..size).ok_or_else(refused)?;
    for _ in 0..count {
        let [kind, flags, l, h] = take(rest, 0)?;
        ensure(kind <= 1 && flags & !0x1f == 0)?;
        // No-propagate and inherit-only require an inheritance target.
        ensure(flags & 0x0c == 0 || flags & 3 != 0)?;
        let n = usize::from(u16::from_le_bytes([l, h]));
        let (ace, tail) = rest.split_at_checked(n).ok_or_else(refused)?;
        let mask = u32::from_le_bytes(take(ace, 4)?);
        let (sid, len) = sid(&ace[8..])?;
        ensure(8 + len == n)?;
        rules.push(Rule {
            allow: kind == 0,
            flags,
            mask,
            sid,
        });
        rest = tail;
    }
    Ok((rules, size))
}

impl Policy {
    pub(super) fn read(file: &File) -> io::Result<Self> {
        let sd = get_security_info(
            file.as_handle(),
            ObjectType::FILE,
            Info::OWNER | Info::GROUP | Info::DACL,
        )
        .map_err(|_| refused())?;
        Self::parse(sd.as_bytes())
    }

    fn parse(data: &[u8]) -> io::Result<Self> {
        // Require SELF_RELATIVE and DACL_PRESENT. Accept only the owner,
        // group and DACL default, inheritance and protection control bits.
        let control = u16::from_le_bytes(take(data, 2)?);
        ensure(
            data.starts_with(&[1, 0])
                && control & 0x8004 == 0x8004
                && control & !0x950f == 0
                && take::<4>(data, 12)? == [0; 4],
        )?;
        let part = |field| {
            let at = u32::from_le_bytes(take(data, field)?) as usize;
            ensure(at >= 20 && at.is_multiple_of(4))?;
            Ok::<_, io::Error>((at, data.get(at..).ok_or_else(refused)?))
        };
        let (o, owner) = part(4)?;
        let (g, group) = part(8)?;
        let (d, dacl) = part(16)?;
        let (owner, olen) = sid(owner)?;
        let (group, glen) = sid(group)?;
        let (rules, dlen) = acl(dacl)?;
        ensure(o == g || o + olen <= g || g + glen <= o)?;
        ensure((d + dlen <= o || o + olen <= d) && (d + dlen <= g || g + glen <= d))?;
        Ok(Self {
            owner,
            group,
            control,
            raw_acl: dacl[..dlen].to_vec(),
            rules,
        })
    }

    pub(super) fn trusted_parent(&self, user: &str, volume_root: bool) -> io::Result<()> {
        let trusted = |s: &str| {
            s == user
                || matches!(
                    s,
                    "S-1-5-18"
                        | "S-1-5-32-544"
                        | "S-1-5-80-956008885-3418522649-1831038044-1853292631-2271478464"
                )
        };
        ensure(trusted(&self.owner))?;
        let allowed = READ_EXECUTE_SYNC | if volume_root { CREATE_DIRECTORIES } else { 0 };
        for r in &self.rules {
            if r.allow && r.flags & INHERIT_ONLY == 0 && !trusted(&r.sid) {
                ensure(r.mask & !allowed == 0)?;
            }
        }
        Ok(())
    }

    pub(super) fn private(&self, user: &str, root: bool, directory: bool) -> io::Result<()> {
        let [r] = self.rules.as_slice() else {
            return Err(refused());
        };
        let inherited = if root { 0 } else { INHERITED };
        let children = if directory { 3 } else { 0 };
        ensure(
            self.owner == user
                && (self.control & PROTECTED != 0) == root
                && r.allow
                && r.sid == user
                && r.mask == FULL_CONTROL
                && r.flags == inherited | children,
        )
    }

    pub(super) fn inherited(&self) -> io::Result<()> {
        ensure(self.control & PROTECTED == 0 && self.rules.iter().all(|r| r.flags & INHERITED != 0))
    }
}

#[cfg(test)]
mod tests {
    use super::super::{inspect, process_user, recovery};
    use super::*;
    use crate::typing::project::tests::Fixture;
    use std::fs;

    #[test]
    fn new_recovery_children_are_owned_by_the_user_and_inherit_only_their_grant() {
        let fixture = Fixture::new();
        let user = process_user().unwrap().unwrap();
        let home = recovery(&fixture.0).unwrap();
        let store = home.join(format!("workspace-{:032x}", 0));
        fs::create_dir(&store).unwrap();
        let journal = store.join("journal");
        fs::write(&journal, b"sample").unwrap();
        for (path, directory) in [(&store, true), (&journal, false)] {
            let policy = Policy::read(&inspect(path, directory).unwrap()).unwrap();
            // Report only policy properties, never paths, principals or file contents.
            assert!(
                policy.private(&user, false, directory).is_ok(),
                "directory={directory} user_owned={} protected={} rules={} inherited={} user_grant={}",
                policy.owner == user,
                policy.control & PROTECTED != 0,
                policy.rules.len(),
                policy.inherited().is_ok(),
                policy
                    .rules
                    .iter()
                    .all(|r| r.sid == user && r.allow && r.mask == FULL_CONTROL),
            );
        }
    }

    // Owner and group share the same test SID. One protected, inheritable
    // allow entry grants that principal full access.
    fn descriptor() -> Vec<u8> {
        let user = [1, 1, 0, 0, 0, 0, 0, 5, 18, 0, 0, 0];
        let mut bytes = vec![
            1, 0, 4, 0x90, 20, 0, 0, 0, 20, 0, 0, 0, 0, 0, 0, 0, 32, 0, 0, 0,
        ];
        bytes.extend(user);
        bytes.extend([2, 0, 28, 0, 1, 0, 0, 0, 0, 3, 20, 0, 255, 1, 31, 0]);
        bytes.extend(user);
        bytes
    }

    #[test]
    fn untrusted_descriptors_never_supply_partial_authority() {
        let bytes = descriptor();
        let p = Policy::parse(&bytes).unwrap();
        p.private("S-1-5-18", true, true).unwrap();
        assert!(p.private("S-1-5-19", true, true).is_err());
        assert!(p.inherited().is_err());
        for len in 0..bytes.len() {
            assert!(Policy::parse(&bytes[..len]).is_err());
        }
        for (offset, value) in [
            (0, 0),
            (2, 0),
            (3, 16),
            (4, 0),
            (8, 21),
            (12, 20),
            (16, 0),
            (19, 255),
            (21, 16),
            (32, 1),
            (34, 0),
            (36, 0),
            (36, 2),
            (40, 5),
            (41, 0x40),
            (42, 4),
            (42, 24),
            (49, 0),
        ] {
            let mut other = bytes.clone();
            other[offset] = value;
            assert!(Policy::parse(&other).is_err(), "offset {offset}");
        }
        for (offset, value) in [(3, 128), (40, 1), (41, 19), (44, 0), (56, 19)] {
            let mut other = bytes.clone();
            other[offset] = value;
            assert!(
                Policy::parse(&other)
                    .unwrap()
                    .private("S-1-5-18", true, true)
                    .is_err()
            );
        }
    }
}
