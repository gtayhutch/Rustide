//! V6 links follow the complete v5 payload. Owners carry stable identities
//! scoped to the verified workspace, independent of display order.
use super::{Damaged, Limit, Reader, Writer};
use crate::compose::{MAX_NAME_BYTES, ServiceId};
use crate::planning::{
    MAX_PATH, MAX_SERVICE_LINKS, MindMap, NodeId, PlanError, ServiceLink, ServiceOwner, Task,
    TaskId,
};
use std::collections::HashSet;

// u16 count. Per link a tag, at most two u64s and two length-prefixed strings.
pub(super) const LIMIT: usize = 2 + MAX_SERVICE_LINKS * (1 + 16 + 4 + MAX_PATH + MAX_NAME_BYTES);

pub(super) fn encode(links: &[ServiceLink]) -> Result<Vec<u8>, PlanError> {
    if links.len() > MAX_SERVICE_LINKS {
        return Err(Limit);
    }
    let mut out = Writer::<LIMIT>(Vec::new());
    out.count(links.len())?;
    for link in links {
        match link.owner {
            ServiceOwner::Task(id) => {
                out.put(&[0])?;
                out.put(&id.number.to_le_bytes())?;
                out.put(&id.creation.to_le_bytes())?;
            }
            ServiceOwner::Node(id) => {
                out.put(&[1])?;
                out.put(&id.creation.to_le_bytes())?;
            }
        }
        out.text(link.service.path().to_str().ok_or(Damaged)?)?;
        out.text(link.service.name())?;
    }
    Ok(out.0)
}

pub(super) fn decode(
    bytes: &[u8],
    store: [u8; 16],
    tasks: &[Task],
    map: &MindMap,
) -> Result<Vec<ServiceLink>, PlanError> {
    if bytes.len() > LIMIT {
        return Err(Damaged);
    }
    let mut input = Reader(bytes);
    let count = input.count(MAX_SERVICE_LINKS)?;
    let mut links = Vec::with_capacity(count);
    for _ in 0..count {
        let owner = match input.byte()? {
            0 => ServiceOwner::Task(TaskId {
                store,
                number: u64::from_le_bytes(input.take()?),
                creation: u64::from_le_bytes(input.take()?),
            }),
            1 => ServiceOwner::Node(NodeId {
                store,
                creation: u64::from_le_bytes(input.take()?),
            }),
            _ => return Err(Damaged),
        };
        owner.validate(tasks, map).map_err(|_| Damaged)?;
        let service = ServiceId::new(input.string(MAX_PATH)?, input.string(MAX_NAME_BYTES)?)
            .map_err(|_| Damaged)?;
        links.push(ServiceLink { owner, service });
    }
    let mut seen = HashSet::new();
    if !input.0.is_empty() || links.iter().any(|link| !seen.insert(link)) {
        return Err(Damaged);
    }
    Ok(links)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::planning::{
        MapPosition, codec,
        map::{Node, NodeKind},
    };

    const STORE: [u8; 16] = [3; 16];

    #[test]
    fn a_v6_link_requires_an_existing_owner_and_a_unique_valid_key() {
        let map = MindMap {
            nodes: vec![Node {
                id: NodeId {
                    store: STORE,
                    creation: 7,
                },
                kind: NodeKind::Note {
                    title: "N".into(),
                    body: String::new(),
                },
                position: MapPosition::default(),
            }],
            links: Vec::new(),
        };
        let mut fixture = vec![1, 0, 1];
        fixture.extend(7u64.to_le_bytes());
        fixture.extend([1, 0, b'p', 1, 0, b's']);
        let read = |bytes: &[u8]| decode(bytes, STORE, &[], &map);
        let links = read(&fixture).unwrap();
        assert_eq!(encode(&links).unwrap(), fixture);
        assert_eq!(links[0].owner(), ServiceOwner::Node(map.nodes[0].id));
        for (offset, value) in [(1, 2), (2, 2), (3, 8), (13, b'.'), (16, b'/'), (16, 255)] {
            let mut bad = fixture.clone();
            bad[offset] = value;
            assert!(matches!(read(&bad), Err(Damaged)));
        }
        let mut repeated = fixture.clone();
        repeated[0] = 2;
        repeated.extend(&fixture[2..]);
        assert!(matches!(read(&repeated), Err(Damaged)));

        let mut bytes = codec::encode(&[], &[], &map, &[], &links, STORE).unwrap();
        assert!(codec::decode(&bytes, 6, STORE).unwrap().service_links == links);
        assert!(matches!(codec::decode(&bytes, 5, STORE), Err(Damaged)));
        for end in 0..bytes.len() {
            assert!(matches!(
                codec::decode(&bytes[..end], 6, STORE),
                Err(Damaged)
            ));
        }
        bytes.push(0);
        assert!(matches!(codec::decode(&bytes, 6, STORE), Err(Damaged)));
    }

    #[test]
    fn full_link_budget_accepts_legacy_task_ids_and_maximum_keys() {
        let tasks =
            codec::decode_tasks(b"\x01\0\x01\0T\x01\0G\x02\0\0\0\0\0\0\0", 1, STORE).unwrap();
        let path = "p".repeat(MAX_PATH);
        let mut links = (0..MAX_SERVICE_LINKS)
            .map(|i| ServiceLink {
                owner: ServiceOwner::Task(tasks[0].id()),
                service: ServiceId::new(&path, &format!("{i:0MAX_NAME_BYTES$}")).unwrap(),
            })
            .collect::<Vec<_>>();
        let bytes = encode(&links).unwrap();
        assert_eq!(bytes.len(), LIMIT);
        assert!(decode(&bytes, STORE, &tasks, &MindMap::default()).unwrap() == links);
        assert!(matches!(
            decode(&bytes, [9; 16], &tasks, &MindMap::default()),
            Err(Damaged)
        ));
        links.push(links[0].clone());
        assert!(matches!(encode(&links), Err(Limit)));
    }
}
