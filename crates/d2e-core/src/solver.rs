//! Pure-Rust, deterministic rigid-transform solver for assembly constraints.
//!
//! The solver works on a candidate [`Assembly`] and only writes solved
//! transforms back at the very end, so a rejected solve leaves its input
//! untouched. There is no Tauri or other host dependency here.
//!
//! Semantics:
//!
//! * A fixed instance is a root and keeps its stored transform. A connected
//!   component without a fixed instance uses its first instance (in assembly
//!   order) as the root.
//! * `faceCoincident` places the child's face anchor at the parent's face
//!   anchor plus `offset` along the parent's world direction, with the child
//!   face pointing opposite the parent face.
//! * `coaxial` places the child's axis anchor at the parent's axis anchor plus
//!   `offset` along the parent's world direction, with both axes pointing the
//!   same way.
//! * `pointCoincident` places the child's point anchor at the parent's point
//!   anchor plus `offset` along the parent's anchor direction, leaving the
//!   child's rotation unchanged.
//! * Constraints are walked from the roots in both directions (a constraint
//!   whose parent is not placed yet can be inverted). A constraint that closes
//!   a loop, or that disagrees with an instance already placed by another
//!   root, is a `constraint_conflict`.
//!
//! Only rotation about the anchor direction is under-determined by a single
//! constraint; this solver picks the minimal rotation that maps the child's
//! local anchor direction onto its required world direction. That choice is
//! deterministic and independent of the parent's spin about the anchor axis.

use crate::{Anchor, AnchorKind, Assembly, ConstraintKind, CoreError, Part, Transform};
use std::collections::VecDeque;

/// Absolute tolerance for comparing translations and unit quaternions.
const SOLVER_TOLERANCE: f64 = 1e-5;

type Vec3 = [f64; 3];

/// A constraint with its anchors resolved to part-local vectors.
struct ResolvedConstraint {
    kind: ConstraintKind,
    offset: f64,
    a_anchor: Vec3,
    a_direction: Vec3,
    b_anchor: Vec3,
    b_direction: Vec3,
}

/// One end of a constraint as seen from a placed instance. `forward` means the
/// edge is walked from the constraint's parent (`a`) to its child (`b`).
#[derive(Clone, Copy)]
struct Edge {
    to: usize,
    constraint: usize,
    forward: bool,
}

/// Solve every constraint in `assembly`, updating instance transforms in
/// place. Returns a typed error (and leaves `assembly` untouched) when the
/// constraints are malformed, cyclic or otherwise conflicting.
pub(crate) fn solve_assembly(parts: &[Part], assembly: &mut Assembly) -> Result<(), CoreError> {
    let instance_count = assembly.instances.len();
    let mut constraints: Vec<ResolvedConstraint> = Vec::with_capacity(assembly.constraints.len());
    let mut adjacency: Vec<Vec<Edge>> = vec![Vec::new(); instance_count];

    for constraint in &assembly.constraints {
        let a = instance_position(assembly, &constraint.a_instance_id)?;
        let b = instance_position(assembly, &constraint.b_instance_id)?;
        if a == b {
            return Err(CoreError::InvalidConstraint(format!(
                "约束“{}”不能把实例连接到自身",
                constraint.id
            )));
        }
        let a_anchor = find_anchor(parts, assembly, a, &constraint.a_anchor_id)?;
        let b_anchor = find_anchor(parts, assembly, b, &constraint.b_anchor_id)?;
        let required = match constraint.kind {
            ConstraintKind::FaceCoincident => AnchorKind::Face,
            ConstraintKind::Coaxial => AnchorKind::Axis,
            ConstraintKind::PointCoincident => AnchorKind::Point,
        };
        if a_anchor.kind != required || b_anchor.kind != required {
            let (kind_label, required_label) = match constraint.kind {
                ConstraintKind::FaceCoincident => ("faceCoincident", "face"),
                ConstraintKind::Coaxial => ("coaxial", "axis"),
                ConstraintKind::PointCoincident => ("pointCoincident", "point"),
            };
            return Err(CoreError::InvalidConstraint(format!(
                "约束“{}”（{kind_label}）需要两个 {required_label} 锚点，但“{}”是 {}、\"{}\" 是 {}",
                constraint.id,
                a_anchor.id,
                anchor_kind_label(a_anchor.kind),
                b_anchor.id,
                anchor_kind_label(b_anchor.kind)
            )));
        }
        let a_direction = if constraint.kind == ConstraintKind::PointCoincident {
            [0.0, 0.0, 1.0]
        } else {
            normalize(a_anchor.direction).ok_or_else(|| {
                CoreError::InvalidConstraint(format!("锚点“{}”的方向向量无效", a_anchor.id))
            })?
        };
        let b_direction = if constraint.kind == ConstraintKind::PointCoincident {
            [0.0, 0.0, 1.0]
        } else {
            normalize(b_anchor.direction).ok_or_else(|| {
                CoreError::InvalidConstraint(format!("锚点“{}”的方向向量无效", b_anchor.id))
            })?
        };
        if !constraint.offset.is_finite() {
            return Err(CoreError::InvalidConstraint(format!(
                "约束“{}”的偏移量必须为有限数值",
                constraint.id
            )));
        }
        if !a_anchor.position.iter().all(|value| value.is_finite())
            || !b_anchor.position.iter().all(|value| value.is_finite())
        {
            return Err(CoreError::InvalidConstraint(format!(
                "约束“{}”的锚点位置无效",
                constraint.id
            )));
        }
        let slot = constraints.len();
        constraints.push(ResolvedConstraint {
            kind: constraint.kind,
            offset: constraint.offset,
            a_anchor: a_anchor.position,
            a_direction,
            b_anchor: b_anchor.position,
            b_direction,
        });
        adjacency[a].push(Edge {
            to: b,
            constraint: slot,
            forward: true,
        });
        adjacency[b].push(Edge {
            to: a,
            constraint: slot,
            forward: false,
        });
    }

    // Roots keep their stored transforms exactly (the math below normalizes
    // quaternions where it needs to); unconstrained instances are their own
    // single-node component and keep theirs too. Keeping roots bit-identical
    // makes repeated load/solve roundtrips stable.
    let stored: Vec<Transform> = assembly
        .instances
        .iter()
        .map(|instance| instance.transform.clone())
        .collect();
    let mut placed: Vec<Option<Transform>> = vec![None; instance_count];
    // Every constraint is examined once. A constraint whose endpoints are
    // already joined by previously examined constraints closes a cycle.
    let mut tree = DisjointSet::new(instance_count);
    let mut processed = vec![false; constraints.len()];
    let mut visited = vec![false; instance_count];

    for start in 0..instance_count {
        if visited[start] {
            continue;
        }
        // Collect the connected component (instance order, edges undirected).
        let mut component = Vec::new();
        let mut stack = vec![start];
        visited[start] = true;
        while let Some(node) = stack.pop() {
            component.push(node);
            for edge in &adjacency[node] {
                if !visited[edge.to] {
                    visited[edge.to] = true;
                    stack.push(edge.to);
                }
            }
        }
        component.sort_unstable();

        let mut roots: Vec<usize> = component
            .iter()
            .copied()
            .filter(|index| assembly.instances[*index].fixed)
            .collect();
        if roots.is_empty() {
            roots.push(component[0]);
        }
        for &root in &roots {
            placed[root] = Some(stored[root].clone());
        }

        let mut queue: VecDeque<usize> = roots.iter().copied().collect();
        while let Some(node) = queue.pop_front() {
            let Some(parent_transform) = placed[node].clone() else {
                continue;
            };
            for edge in &adjacency[node] {
                if processed[edge.constraint] {
                    continue;
                }
                processed[edge.constraint] = true;
                let expected = place_neighbor(
                    &parent_transform,
                    &constraints[edge.constraint],
                    edge.forward,
                );
                let neighbor = edge.to;
                if placed[neighbor].is_none() {
                    placed[neighbor] = Some(expected);
                    tree.union(node, neighbor);
                    queue.push_back(neighbor);
                    continue;
                }
                if tree.find(node) == tree.find(neighbor) {
                    // This constraint closes a loop inside one placed tree.
                    // Rejected even when the loop happens to be numerically
                    // consistent.
                    return Err(conflict_error(assembly, edge.constraint, node, neighbor));
                }
                // Two trees rooted at different fixed instances meet: they are
                // compatible only if the relation already holds for both
                // placed transforms.
                let existing = placed[neighbor]
                    .clone()
                    .expect("a placed neighbor has a transform");
                if !transform_matches(&expected, &existing, SOLVER_TOLERANCE) {
                    return Err(conflict_error(assembly, edge.constraint, node, neighbor));
                }
                // Compatible roots join one placed tree; any later constraint
                // between the two trees will be detected as a cycle.
                tree.union(node, neighbor);
            }
        }
        for &node in &component {
            if placed[node].is_none() {
                return Err(CoreError::ConstraintConflict(format!(
                    "装配体“{}”的实例“{}”无法从根实例定位",
                    assembly.name, assembly.instances[node].name
                )));
            }
        }
    }

    for (instance, transform) in assembly.instances.iter_mut().zip(placed) {
        if let Some(transform) = transform {
            instance.transform = transform;
        }
    }
    Ok(())
}

/// Minimal union-find used only for cycle detection while walking constraints.
struct DisjointSet {
    parent: Vec<usize>,
}

impl DisjointSet {
    fn new(count: usize) -> Self {
        Self {
            parent: (0..count).collect(),
        }
    }

    fn find(&mut self, index: usize) -> usize {
        let mut root = index;
        while self.parent[root] != root {
            root = self.parent[root];
        }
        let mut current = index;
        while self.parent[current] != current {
            let next = self.parent[current];
            self.parent[current] = root;
            current = next;
        }
        root
    }

    fn union(&mut self, a: usize, b: usize) {
        let (root_a, root_b) = (self.find(a), self.find(b));
        if root_a != root_b {
            self.parent[root_b] = root_a;
        }
    }
}

fn instance_position(assembly: &Assembly, instance_id: &str) -> Result<usize, CoreError> {
    assembly
        .instances
        .iter()
        .position(|instance| instance.id == instance_id)
        .ok_or_else(|| CoreError::InstanceNotFound(instance_id.to_owned()))
}

fn find_anchor<'a>(
    parts: &'a [Part],
    assembly: &Assembly,
    instance_index: usize,
    anchor_id: &str,
) -> Result<&'a Anchor, CoreError> {
    let instance = &assembly.instances[instance_index];
    let part = parts
        .iter()
        .find(|part| part.id == instance.part_id)
        .ok_or_else(|| CoreError::PartNotFound(instance.part_id.clone()))?;
    part.anchors
        .iter()
        .find(|anchor| anchor.id == anchor_id)
        .ok_or_else(|| CoreError::AnchorNotFound {
            instance: instance.id.clone(),
            anchor: anchor_id.to_owned(),
        })
}

fn anchor_kind_label(kind: AnchorKind) -> &'static str {
    match kind {
        AnchorKind::Face => "face 锚点",
        AnchorKind::Axis => "axis 锚点",
        AnchorKind::Point => "point 锚点",
    }
}

fn conflict_error(
    assembly: &Assembly,
    constraint: usize,
    node: usize,
    neighbor: usize,
) -> CoreError {
    CoreError::ConstraintConflict(format!(
        "装配体“{}”的约束“{}”形成了约束环，或与实例“{}”和“{}”的已求解位置不一致",
        assembly.name,
        assembly.constraints[constraint].id,
        assembly.instances[node].name,
        assembly.instances[neighbor].name
    ))
}

/// Compute the transform of the instance on the far side of `edge` from the
/// already-placed `parent_transform`. Walking an edge backwards inverts the
/// relation: the `b` side acts as the parent. For `faceCoincident` the offset
/// keeps its sign (`posA = posB + offset * dirB` because `dirA = -dirB`); for
/// `coaxial` it flips sign (`posA = posB - offset * dirB`).
fn place_neighbor(
    parent_transform: &Transform,
    constraint: &ResolvedConstraint,
    forward: bool,
) -> Transform {
    if constraint.kind == ConstraintKind::PointCoincident {
        let (parent_anchor, child_anchor) = if forward {
            (constraint.a_anchor, constraint.b_anchor)
        } else {
            (constraint.b_anchor, constraint.a_anchor)
        };
        let offset = if forward {
            constraint.offset
        } else {
            -constraint.offset
        };
        let parent_rotation = Quat::from_array(parent_transform.rotation).unwrap_or(Quat::IDENTITY);
        let parent_direction_world = parent_rotation.rotate(constraint.a_direction);
        let parent_anchor_world = add(
            parent_transform.translation,
            parent_rotation.rotate(parent_anchor),
        );
        let anchor_world = add(parent_anchor_world, scale(parent_direction_world, offset));
        let child_rotation = Quat::from_array(parent_transform.rotation).unwrap_or(Quat::IDENTITY);
        let child_translation = sub(anchor_world, child_rotation.rotate(child_anchor));
        return Transform {
            translation: child_translation,
            rotation: parent_transform.rotation,
        };
    }
    let (parent_anchor, parent_direction, child_anchor, child_direction) = if forward {
        (
            constraint.a_anchor,
            constraint.a_direction,
            constraint.b_anchor,
            constraint.b_direction,
        )
    } else {
        (
            constraint.b_anchor,
            constraint.b_direction,
            constraint.a_anchor,
            constraint.a_direction,
        )
    };
    let offset = match (forward, constraint.kind) {
        (false, ConstraintKind::Coaxial) => -constraint.offset,
        _ => constraint.offset,
    };

    let parent_rotation = Quat::from_array(parent_transform.rotation).unwrap_or(Quat::IDENTITY);
    let parent_direction_world = parent_rotation.rotate(parent_direction);
    let parent_anchor_world = add(
        parent_transform.translation,
        parent_rotation.rotate(parent_anchor),
    );
    let target_direction = match constraint.kind {
        ConstraintKind::FaceCoincident => neg(parent_direction_world),
        ConstraintKind::Coaxial => parent_direction_world,
        ConstraintKind::PointCoincident => parent_direction_world,
    };
    // The child's rotation is the minimal rotation from its local anchor
    // direction onto the required world direction.
    let child_rotation = quat_from_to(child_direction, target_direction);
    let anchor_world = add(parent_anchor_world, scale(parent_direction_world, offset));
    let child_translation = sub(anchor_world, child_rotation.rotate(child_anchor));
    Transform {
        translation: child_translation,
        rotation: child_rotation.to_array(),
    }
}

/// Compare two rigid transforms within `tolerance`. Unit quaternions `q` and
/// `-q` describe the same rotation and compare as equal.
fn transform_matches(a: &Transform, b: &Transform, tolerance: f64) -> bool {
    if a.translation
        .iter()
        .zip(&b.translation)
        .any(|(left, right)| (left - right).abs() > tolerance)
    {
        return false;
    }
    let (Some(qa), Some(qb)) = (Quat::from_array(a.rotation), Quat::from_array(b.rotation)) else {
        return false;
    };
    let equal = |sign: f64| {
        (qa.x - sign * qb.x)
            .abs()
            .max((qa.y - sign * qb.y).abs())
            .max((qa.z - sign * qb.z).abs())
            .max((qa.w - sign * qb.w).abs())
            <= tolerance
    };
    equal(1.0) || equal(-1.0)
}

#[derive(Debug, Clone, Copy)]
struct Quat {
    x: f64,
    y: f64,
    z: f64,
    w: f64,
}

impl Quat {
    const IDENTITY: Self = Self {
        x: 0.0,
        y: 0.0,
        z: 0.0,
        w: 1.0,
    };

    /// Unit quaternion from `[x, y, z, w]`; rejects non-finite values and zero.
    fn from_array(values: [f64; 4]) -> Option<Self> {
        if values.iter().any(|value| !value.is_finite()) {
            return None;
        }
        let norm = values.iter().map(|value| value * value).sum::<f64>().sqrt();
        if norm == 0.0 || !norm.is_finite() {
            return None;
        }
        Some(Self {
            x: values[0] / norm,
            y: values[1] / norm,
            z: values[2] / norm,
            w: values[3] / norm,
        })
    }

    fn to_array(self) -> [f64; 4] {
        [self.x, self.y, self.z, self.w]
    }

    /// Rotate `vector` by this unit quaternion: `q * v * q^-1`.
    fn rotate(self, vector: Vec3) -> Vec3 {
        let axis = [self.x, self.y, self.z];
        let twice_cross = scale(cross(axis, vector), 2.0);
        add(
            add(vector, scale(twice_cross, self.w)),
            cross(axis, twice_cross),
        )
    }
}

/// Minimal rotation taking unit vector `from` onto unit vector `to`.
fn quat_from_to(from: Vec3, to: Vec3) -> Quat {
    let cosine = dot(from, to);
    if cosine > 1.0 - 1e-12 {
        return Quat::IDENTITY;
    }
    if cosine < -1.0 + 1e-9 {
        // Opposite directions: any axis perpendicular to `from` works; pick a
        // helper axis deterministically, avoiding a near-zero cross product.
        let helper = if from[0].abs() < 0.9 {
            [1.0, 0.0, 0.0]
        } else {
            [0.0, 1.0, 0.0]
        };
        let axis = normalize(cross(from, helper)).unwrap_or([1.0, 0.0, 0.0]);
        return Quat {
            x: axis[0],
            y: axis[1],
            z: axis[2],
            w: 0.0,
        };
    }
    let axis = cross(from, to);
    // For cosine > -1 the scalar part is positive, so the result is non-zero.
    let q = Quat {
        x: axis[0],
        y: axis[1],
        z: axis[2],
        w: 1.0 + cosine,
    };
    Quat::from_array(q.to_array()).unwrap_or(Quat::IDENTITY)
}

fn add(a: Vec3, b: Vec3) -> Vec3 {
    [a[0] + b[0], a[1] + b[1], a[2] + b[2]]
}

fn sub(a: Vec3, b: Vec3) -> Vec3 {
    [a[0] - b[0], a[1] - b[1], a[2] - b[2]]
}

fn neg(a: Vec3) -> Vec3 {
    [-a[0], -a[1], -a[2]]
}

fn scale(a: Vec3, factor: f64) -> Vec3 {
    [a[0] * factor, a[1] * factor, a[2] * factor]
}

fn dot(a: Vec3, b: Vec3) -> f64 {
    a[0] * b[0] + a[1] * b[1] + a[2] * b[2]
}

fn cross(a: Vec3, b: Vec3) -> Vec3 {
    [
        a[1] * b[2] - a[2] * b[1],
        a[2] * b[0] - a[0] * b[2],
        a[0] * b[1] - a[1] * b[0],
    ]
}

fn normalize(a: Vec3) -> Option<Vec3> {
    if a.iter().any(|value| !value.is_finite()) {
        return None;
    }
    let length = dot(a, a).sqrt();
    if length == 0.0 || !length.is_finite() {
        return None;
    }
    Some(scale(a, 1.0 / length))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{
        Anchor, AnchorKind, Assembly, AssemblyConstraint, AssemblyInstance, ConstraintKind,
        Transform,
    };

    fn anchor(id: &str, kind: AnchorKind, position: Vec3, direction: Vec3) -> Anchor {
        Anchor {
            id: id.to_owned(),
            name: id.to_owned(),
            kind,
            position,
            direction,
        }
    }

    fn part(id: &str, anchors: Vec<Anchor>) -> Part {
        Part {
            id: id.to_owned(),
            name: id.to_owned(),
            description: String::new(),
            anchors,
        }
    }

    fn instance(id: &str, part_id: &str, translation: Vec3, fixed: bool) -> AssemblyInstance {
        AssemblyInstance {
            id: id.to_owned(),
            part_id: part_id.to_owned(),
            name: id.to_owned(),
            transform: Transform {
                translation,
                rotation: [0.0, 0.0, 0.0, 1.0],
            },
            fixed,
        }
    }

    fn constraint(
        id: &str,
        kind: ConstraintKind,
        a: (&str, &str),
        b: (&str, &str),
        offset: f64,
    ) -> AssemblyConstraint {
        AssemblyConstraint {
            id: id.to_owned(),
            kind,
            a_instance_id: a.0.to_owned(),
            a_anchor_id: a.1.to_owned(),
            b_instance_id: b.0.to_owned(),
            b_anchor_id: b.1.to_owned(),
            offset,
        }
    }

    fn face_parts() -> Vec<Part> {
        vec![
            part(
                "a",
                vec![
                    anchor("top", AnchorKind::Face, [0.0, 0.0, 4.0], [0.0, 0.0, 1.0]),
                    anchor(
                        "bottom",
                        AnchorKind::Face,
                        [0.0, 0.0, -5.0],
                        [0.0, 0.0, -1.0],
                    ),
                    anchor("x", AnchorKind::Axis, [0.0, 0.0, 0.0], [1.0, 0.0, 0.0]),
                ],
            ),
            part(
                "b",
                vec![
                    anchor("top", AnchorKind::Face, [0.0, 0.0, 4.0], [0.0, 0.0, 1.0]),
                    anchor(
                        "bottom",
                        AnchorKind::Face,
                        [0.0, 0.0, -5.0],
                        [0.0, 0.0, -1.0],
                    ),
                    anchor("x", AnchorKind::Axis, [0.0, 0.0, 0.0], [1.0, 0.0, 0.0]),
                ],
            ),
        ]
    }

    fn assembly(
        instances: Vec<AssemblyInstance>,
        constraints: Vec<AssemblyConstraint>,
    ) -> Assembly {
        Assembly {
            id: "assembly-1".to_owned(),
            name: "test".to_owned(),
            description: String::new(),
            instances,
            constraints,
        }
    }

    const CLOSE: f64 = 1e-9;

    fn assert_close(actual: f64, expected: f64) {
        assert!(
            (actual - expected).abs() <= 1e-9,
            "expected {expected}, got {actual}"
        );
    }

    #[test]
    fn face_coincident_uses_parent_direction_for_offset_and_flips_child() {
        let parts = face_parts();
        let mut assembly = assembly(
            vec![
                instance("parent", "a", [10.0, 0.0, 0.0], true),
                instance("child", "b", [0.0, 0.0, 0.0], false),
            ],
            vec![constraint(
                "c1",
                ConstraintKind::FaceCoincident,
                ("parent", "top"),
                ("child", "bottom"),
                2.0,
            )],
        );
        solve_assembly(&parts, &mut assembly).expect("solvable");
        let child = &assembly.instances[1];
        // parent top = (10, 0, 4); +2 along +Z = (10, 0, 6); child bottom is at
        // local (0, 0, -5), unrotated, so the child origin is at z = 11.
        assert_close(child.transform.translation[0], 10.0);
        assert_close(child.transform.translation[1], 0.0);
        assert_close(child.transform.translation[2], 11.0);
        let q = Quat::from_array(child.transform.rotation).expect("unit quaternion");
        let world_direction = q.rotate([0.0, 0.0, -1.0]);
        assert!(
            (world_direction[2] + 1.0).abs() <= CLOSE,
            "child face points opposite the parent"
        );
    }

    #[test]
    fn rotated_fixed_parent_produces_a_rotated_child() {
        let parts = face_parts();
        let s = std::f64::consts::FRAC_1_SQRT_2;
        let mut assembly = assembly(
            vec![
                {
                    let mut parent = instance("parent", "a", [0.0, 0.0, 0.0], true);
                    parent.transform.rotation = [s, 0.0, 0.0, s]; // +90deg about X
                    parent
                },
                instance("child", "b", [0.0, 0.0, 0.0], false),
            ],
            vec![constraint(
                "c1",
                ConstraintKind::FaceCoincident,
                ("parent", "top"),
                ("child", "bottom"),
                0.0,
            )],
        );
        solve_assembly(&parts, &mut assembly).expect("solvable");
        let child = &assembly.instances[1];
        // Chassis top anchor rotates to (0, -4, 0) with direction (0, -1, 0).
        // The minimal child rotation maps local -Z onto +Y: +90deg about X.
        assert_close(child.transform.translation[0], 0.0);
        assert_close(child.transform.translation[1], -9.0);
        assert_close(child.transform.translation[2], 0.0);
        let q = Quat::from_array(child.transform.rotation).expect("unit quaternion");
        let bottom_world = add(child.transform.translation, q.rotate([0.0, 0.0, -5.0]));
        assert_close(bottom_world[1], -4.0);
        let direction = q.rotate([0.0, 0.0, -1.0]);
        assert_close(direction[1], 1.0);
    }

    #[test]
    fn coaxial_aligns_same_direction_and_can_be_walked_backwards() {
        let parts = face_parts();
        let s = std::f64::consts::FRAC_1_SQRT_2;
        // Fixed child is rotated 90deg about Z: local +X points along +Y.
        // The non-fixed parent must line its +X up with +Y too, and sit at
        // child_anchor - offset * world direction.
        let mut assembly = assembly(
            vec![instance("parent", "a", [0.0, 0.0, 0.0], false), {
                let mut child = instance("child", "b", [0.0, 0.0, 0.0], true);
                child.transform.rotation = [0.0, 0.0, s, s]; // +90deg about Z
                child
            }],
            vec![constraint(
                "c1",
                ConstraintKind::Coaxial,
                ("parent", "x"),
                ("child", "x"),
                30.0,
            )],
        );
        solve_assembly(&parts, &mut assembly).expect("solvable");
        let parent = &assembly.instances[0];
        // child axis world position = (0,0,0), direction = +Y. The constraint
        // is child = parent + 30 * +X, so parent origin = (0, -30, 0).
        assert_close(parent.transform.translation[0], 0.0);
        assert_close(parent.transform.translation[1], -30.0);
        assert_close(parent.transform.translation[2], 0.0);
        let q = Quat::from_array(parent.transform.rotation).expect("unit quaternion");
        let direction = q.rotate([1.0, 0.0, 0.0]);
        assert_close(direction[1], 1.0);
        let child_q = Quat::from_array(assembly.instances[1].transform.rotation).expect("unit");
        assert!(transform_matches(
            &Transform {
                translation: parent.transform.translation,
                rotation: child_q.to_array(),
            },
            &assembly.instances[0].transform,
            SOLVER_TOLERANCE
        ));
    }

    #[test]
    fn unfixed_component_uses_its_first_instance_as_root() {
        let parts = face_parts();
        let mut assembly = assembly(
            vec![
                instance("first", "a", [5.0, 6.0, 7.0], false),
                instance("second", "b", [0.0, 0.0, 0.0], false),
            ],
            vec![constraint(
                "c1",
                ConstraintKind::FaceCoincident,
                ("second", "top"),
                ("first", "bottom"),
                1.0,
            )],
        );
        solve_assembly(&parts, &mut assembly).expect("solvable");
        // "first" is the root and keeps its stored transform even though the
        // constraint runs from "second" to "first".
        assert_eq!(assembly.instances[0].transform.translation, [5.0, 6.0, 7.0]);
        assert_eq!(
            assembly.instances[0].transform.rotation,
            [0.0, 0.0, 0.0, 1.0]
        );
        // "second" top at (0,0,4) must coincide with first bottom at
        // (5,6,7)+(0,0,-5) = (5,6,2), offset -1 along second's +Z.
        // => second origin = (5, 6, 2) - (0,0,4) - (0,0,1) = (5, 6, -3).
        assert_close(assembly.instances[1].transform.translation[0], 5.0);
        assert_close(assembly.instances[1].transform.translation[1], 6.0);
        assert_close(assembly.instances[1].transform.translation[2], -3.0);
        let q = Quat::from_array(assembly.instances[1].transform.rotation).expect("unit");
        // Constraint a is "second.top": its world direction must be opposite
        // the child "first.bottom" world direction, i.e. +Z here.
        assert_close(q.rotate([0.0, 0.0, 1.0])[2], 1.0);
    }

    #[test]
    fn cycles_and_conflicting_fixed_instances_are_rejected_without_changes() {
        let parts = face_parts();

        let mut cyclic = assembly(
            vec![
                instance("parent", "a", [0.0, 0.0, 0.0], true),
                instance("child", "b", [0.0, 0.0, 0.0], false),
            ],
            vec![
                constraint(
                    "c1",
                    ConstraintKind::FaceCoincident,
                    ("parent", "top"),
                    ("child", "bottom"),
                    0.0,
                ),
                constraint(
                    "c2",
                    ConstraintKind::FaceCoincident,
                    ("parent", "top"),
                    ("child", "bottom"),
                    0.0,
                ),
            ],
        );
        let before = cyclic.clone();
        let error = solve_assembly(&parts, &mut cyclic).unwrap_err();
        assert_eq!(error.code(), "constraint_conflict");
        assert_eq!(
            cyclic, before,
            "a rejected solve must leave the assembly unchanged"
        );

        // Two fixed instances with a constraint that they do not satisfy.
        let mut conflicting = assembly(
            vec![
                instance("parent", "a", [0.0, 0.0, 0.0], true),
                instance("child", "b", [100.0, 0.0, 0.0], true),
            ],
            vec![constraint(
                "c1",
                ConstraintKind::FaceCoincident,
                ("parent", "top"),
                ("child", "bottom"),
                0.0,
            )],
        );
        let before = conflicting.clone();
        let error = solve_assembly(&parts, &mut conflicting).unwrap_err();
        assert_eq!(error.code(), "constraint_conflict");
        assert_eq!(conflicting, before);

        // Two fixed instances whose stored transforms already satisfy the
        // relation are compatible.
        let mut consistent = assembly(
            vec![
                instance("parent", "a", [0.0, 0.0, 0.0], true),
                instance("child", "b", [0.0, 0.0, 9.0], true),
            ],
            vec![constraint(
                "c1",
                ConstraintKind::FaceCoincident,
                ("parent", "top"),
                ("child", "bottom"),
                0.0,
            )],
        );
        solve_assembly(&parts, &mut consistent).expect("consistent fixed instances are allowed");
        assert_close(consistent.instances[1].transform.translation[2], 9.0);
    }

    #[test]
    fn wrong_anchor_kind_and_missing_anchor_are_typed_errors() {
        let parts = face_parts();
        let mut wrong_kind = assembly(
            vec![
                instance("parent", "a", [0.0, 0.0, 0.0], true),
                instance("child", "b", [0.0, 0.0, 0.0], false),
            ],
            vec![constraint(
                "c1",
                ConstraintKind::FaceCoincident,
                ("parent", "x"),
                ("child", "bottom"),
                0.0,
            )],
        );
        let before = wrong_kind.clone();
        assert_eq!(
            solve_assembly(&parts, &mut wrong_kind).unwrap_err().code(),
            "invalid_constraint"
        );
        assert_eq!(wrong_kind, before);

        let mut missing = assembly(
            vec![
                instance("parent", "a", [0.0, 0.0, 0.0], true),
                instance("child", "b", [0.0, 0.0, 0.0], false),
            ],
            vec![constraint(
                "c1",
                ConstraintKind::Coaxial,
                ("parent", "x"),
                ("child", "nope"),
                0.0,
            )],
        );
        assert_eq!(
            solve_assembly(&parts, &mut missing).unwrap_err().code(),
            "anchor_not_found"
        );
    }
}
