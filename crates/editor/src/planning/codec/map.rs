//! V4 map data. Store IDs come from the checked envelope. Node order fixes
//! the correspondence between positions and authored notes or task links.
use super::{Damaged, MAX_MAP_PAYLOAD, Reader, Writer};
use crate::planning::{
    MAX_LABEL, MAX_MAP_LINKS, MAX_NODES, MAX_TEXT, MAX_TITLE, MapLink, MapPosition, MindMap,
    NodeId, PlanError, Task, TaskId,
    map::{Node, NodeKind},
};

pub(super) fn encode(map: &MindMap, store: [u8; 16], tasks: &[Task]) -> Result<Vec<u8>, PlanError> {
    map.validate(store, tasks)?;
    let mut out = Writer::<MAX_MAP_PAYLOAD>(Vec::new());
    out.count(map.nodes.len())?;
    for node in &map.nodes {
        out.put(&node.position.x.to_le_bytes())?;
        out.put(&node.position.y.to_le_bytes())?;
    }
    for node in &map.nodes {
        out.put(&node.id.creation.to_le_bytes())?;
        match &node.kind {
            NodeKind::Note { title, body } => {
                out.put(&[0])?;
                out.text(title)?;
                out.text(body)?;
            }
            NodeKind::Task(id) => {
                out.put(&[1])?;
                out.put(&id.number.to_le_bytes())?;
                out.put(&id.creation.to_le_bytes())?;
            }
        }
    }
    out.count(map.links.len())?;
    for link in &map.links {
        out.put(&link.from.creation.to_le_bytes())?;
        out.put(&link.to.creation.to_le_bytes())?;
        out.text(&link.label)?;
    }
    Ok(out.0)
}

pub(super) fn decode(bytes: &[u8], store: [u8; 16], tasks: &[Task]) -> Result<MindMap, PlanError> {
    if bytes.len() > MAX_MAP_PAYLOAD {
        return Err(Damaged);
    }
    let mut input = Reader(bytes);
    let count = input.count(MAX_NODES)?;
    let (layout, records) = input.0.split_at_checked(count * 8).ok_or(Damaged)?;
    let mut positions = Reader(layout);
    let mut records = Reader(records);
    let node_id = |creation| NodeId {
        store,
        creation: u64::from_le_bytes(creation),
    };
    let mut nodes = Vec::with_capacity(count);
    for _ in 0..count {
        let position = MapPosition {
            x: i32::from_le_bytes(positions.take()?),
            y: i32::from_le_bytes(positions.take()?),
        };
        let id = node_id(records.take()?);
        let kind = match records.byte()? {
            0 => NodeKind::Note {
                title: records.text(MAX_TITLE)?,
                body: records.string(MAX_TEXT)?.to_owned(),
            },
            1 => NodeKind::Task(TaskId {
                store,
                number: u64::from_le_bytes(records.take()?),
                creation: u64::from_le_bytes(records.take()?),
            }),
            _ => return Err(Damaged),
        };
        nodes.push(Node { id, kind, position });
    }
    let mut links = Vec::new();
    for _ in 0..records.count(MAX_MAP_LINKS)? {
        links.push(MapLink {
            from: node_id(records.take()?),
            to: node_id(records.take()?),
            label: records.text(MAX_LABEL)?,
        });
    }
    if !records.0.is_empty() {
        return Err(Damaged);
    }
    let map = MindMap { nodes, links };
    // References, duplicates, positions and note fields must meet the same
    // invariants as new edits before a plan can be displayed.
    map.validate(store, tasks).map_err(|_| Damaged)?;
    Ok(map)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::planning::codec::{self, decode_tasks};

    const STORE: [u8; 16] = [4; 16];

    fn fixture() -> (Vec<Task>, MindMap) {
        let tasks = decode_tasks(b"\x01\0\x01\0T\x01\0G\x02\0\0\0\0\0\0\0", 1, STORE).unwrap();
        let from = NodeId {
            store: STORE,
            creation: 1,
        };
        let to = NodeId {
            store: STORE,
            creation: 2,
        };
        let nodes = vec![
            Node {
                id: from,
                kind: NodeKind::Note {
                    title: "A".into(),
                    body: String::new(),
                },
                position: MapPosition { x: -11, y: 0 },
            },
            Node {
                id: to,
                kind: NodeKind::Task(tasks[0].id()),
                position: MapPosition { x: 42, y: -7 },
            },
        ];
        let links = vec![MapLink {
            from,
            to,
            label: "L".into(),
        }];
        (tasks, MindMap { nodes, links })
    }

    #[test]
    fn moving_a_node_changes_only_the_layout_bytes() {
        let (tasks, mut map) = fixture();
        let original = encode(&map, STORE, &tasks).unwrap();
        assert!(decode(&original, STORE, &tasks).unwrap() == map);
        map.nodes[1].position.x = 1_000_000;
        let changed = encode(&map, STORE, &tasks).unwrap();
        assert_eq!(original[..10], changed[..10]);
        assert_eq!(changed[10..14], 1_000_000i32.to_le_bytes());
        assert_eq!(original[14..], changed[14..]);
        assert!(decode(&changed, STORE, &tasks).unwrap() == map);
    }

    #[test]
    fn invalid_node_and_link_fields_cannot_make_a_partial_map() {
        let (tasks, map) = fixture();
        let bytes = encode(&map, STORE, &tasks).unwrap();
        assert_eq!(bytes.len(), 78);
        for (offset, value) in [
            (1, 255),
            (5, 127), // Node count and out-of-range coordinate.
            (18, 0),
            (26, 2),
            (29, 255), // Zero ID, kind, and note text.
            (32, 1),
            (41, 2),
            (49, 1), // Duplicate node, missing task, changed task creation.
            (58, 255),
            (59, 9),
            (67, 9),
            (77, 0), // Link count, endpoints and label.
        ] {
            let mut invalid = bytes.clone();
            invalid[offset] = value;
            assert!(
                matches!(decode(&invalid, STORE, &tasks), Err(Damaged)),
                "byte {offset}"
            );
        }
        assert!(matches!(decode(&bytes, [9; 16], &tasks), Err(Damaged)));
    }

    #[test]
    fn full_notes_and_link_labels_fit_the_map_budget_together() {
        let nodes = (0..MAX_NODES)
            .map(|index| Node {
                id: NodeId {
                    store: STORE,
                    creation: index as u64 + 1,
                },
                kind: NodeKind::Note {
                    title: "é".repeat(MAX_TITLE / 2),
                    body: "x".repeat(MAX_TEXT),
                },
                position: MapPosition {
                    x: index as i32,
                    y: -1,
                },
            })
            .collect::<Vec<_>>();
        let links = (0..MAX_MAP_LINKS)
            .map(|index| MapLink {
                from: nodes[index % MAX_NODES].id,
                to: nodes[(index + 1 + index / MAX_NODES) % MAX_NODES].id,
                label: "a".repeat(MAX_LABEL),
            })
            .collect();
        let map = MindMap { nodes, links };
        let bytes = encode(&map, STORE, &[]).unwrap();
        assert_eq!(
            bytes.len(),
            4 + MAX_NODES * (21 + MAX_TITLE + MAX_TEXT) + MAX_MAP_LINKS * (18 + MAX_LABEL)
        );
        assert!(bytes.len() <= MAX_MAP_PAYLOAD);
        assert!(decode(&bytes, STORE, &[]).unwrap() == map);
    }

    #[test]
    fn every_v4_prefix_and_incorrect_board_length_is_refused() {
        let (tasks, map) = fixture();
        let order = [tasks[0].id()];
        let current = codec::encode(&tasks, &order, &map, &[], &[], STORE).unwrap();
        let mut bytes = codec::split_section(&current).unwrap().0.to_vec();
        let read = |bytes: &[u8]| codec::decode(bytes, 4, STORE);
        assert!(read(&bytes).unwrap().map == map);
        for end in 0..bytes.len() {
            assert!(matches!(read(&bytes[..end]), Err(Damaged)));
        }
        let len = u32::from_le_bytes(bytes[..4].try_into().unwrap());
        for invalid in [0, len - 1, len + 1, u32::MAX] {
            bytes[..4].copy_from_slice(&invalid.to_le_bytes());
            assert!(matches!(read(&bytes), Err(Damaged)));
        }
        bytes[..4].copy_from_slice(&len.to_le_bytes());
        bytes.push(0);
        assert!(matches!(read(&bytes), Err(Damaged)));
    }
}
