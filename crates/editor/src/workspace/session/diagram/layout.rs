//! Place entry points on the left and dependencies in successive columns.
//! Visit each service once, starting a new traversal for disconnected cycles.
use super::{Analysis, DiagramEdge, DiagramNode};
use crate::planning::MapPosition;
use std::collections::{BTreeMap, BTreeSet, VecDeque};

pub(super) fn connect(facts: &Analysis, nodes: &mut [DiagramNode]) -> Vec<DiagramEdge> {
    let mut incoming = vec![false; nodes.len()];
    let mut outgoing = vec![Vec::new(); nodes.len()];
    let indices: BTreeMap<_, _> = facts
        .services()
        .iter()
        .enumerate()
        .map(|(i, s)| (s.name(), i))
        .collect();
    let mut edges: Vec<_> = facts
        .dependencies()
        .iter()
        .map(|d| {
            // The extractor only emits an edge inside a declared service.
            let from = indices[d.dependent()];
            let target = indices.get(d.target()).copied();
            if let Some(i) = target {
                incoming[i] = true;
                outgoing[from].push(i);
            }
            DiagramEdge {
                from,
                target,
                issue: None,
            }
        })
        .collect();
    for diagnostic in facts.diagnostics() {
        edges[diagnostic.dependency_index()].issue = Some(diagnostic.issue());
    }

    let mut queue = VecDeque::new();
    let mut placed = vec![false; nodes.len()];
    let mut reserved = BTreeSet::new();
    let mut rows = vec![0; nodes.len()];
    for (i, node) in nodes.iter().enumerate() {
        if node.manual {
            reserved.insert((node.position.x, node.position.y));
        }
        if !incoming[i] {
            queue.push_back((i, 0));
            placed[i] = true;
        }
    }
    let mut remaining = 0..nodes.len();
    while let Some((i, column)) = queue.pop_front().or_else(|| {
        remaining
            .find(|&start| !placed[start])
            .map(|start| (start, 0))
    }) {
        placed[i] = true;
        if !nodes[i].manual {
            let x = column as i32 * 280;
            let y = &mut rows[column];
            while reserved.contains(&(x, *y)) {
                *y += 96;
            }
            nodes[i].position = MapPosition { x, y: *y };
            *y += 96;
        }
        for &next in &outgoing[i] {
            if !placed[next] {
                placed[next] = true;
                queue.push_back((next, column + 1));
            }
        }
    }
    edges
}
