# Manual assembly contract — iteration 2

This is the implementation contract for the first manual assembly loop. It is
intentionally small: instances, rigid transforms, fixed instances and two
anchor-based constraints. AI is not involved.

## Domain shapes (camelCase JSON)

```ts
type AnchorKind = "face" | "axis" | "point";

interface Anchor {
  id: string;
  name: string;
  kind: AnchorKind;
  position: [number, number, number];
  direction: [number, number, number];
}

interface Part {
  id: string;
  name: string;
  description: string;
  anchors: Anchor[];
}

interface Transform {
  translation: [number, number, number];
  rotation: [number, number, number, number]; // quaternion x, y, z, w
}

interface AssemblyInstance {
  id: string;
  partId: string;
  name: string;
  transform: Transform;
  fixed: boolean;
}

type ConstraintKind = "faceCoincident" | "coaxial";

interface AssemblyConstraint {
  id: string;
  kind: ConstraintKind;
  aInstanceId: string;
  aAnchorId: string;
  bInstanceId: string;
  bAnchorId: string;
  offset: number;
}

interface Assembly {
  id: string;
  name: string;
  description: string;
  instances: AssemblyInstance[];
  constraints: AssemblyConstraint[];
}
```

`Assembly.partIds` is removed. Existing version-1 workspaces are migrated to
version 2: each `partId` becomes an instance, the first instance is fixed, and
instances are laid out in a row. Parts without anchors get the default anchors
below. The migrated workspace is saved as version 2.

## Commands

All commands return the complete `AppSnapshot` and operate on the active
project. Errors use the existing `{ code, message }` shape.

| Command | Arguments |
| --- | --- |
| `add_assembly_instance` | `{ assemblyId, partId }` |
| `remove_assembly_instance` | `{ assemblyId, instanceId }` |
| `set_instance_transform` | `{ assemblyId, instanceId, translation, rotation }` |
| `set_instance_fixed` | `{ assemblyId, instanceId, fixed }` |
| `add_assembly_constraint` | `{ assemblyId, kind, aInstanceId, aAnchorId, bInstanceId, bAnchorId, offset }` |
| `remove_assembly_constraint` | `{ assemblyId, constraintId }` |

Stable error codes include `assembly_not_found`, `instance_not_found`,
`part_not_found`, `anchor_not_found`, `constraint_not_found`,
`invalid_constraint`, `constraint_conflict` and `invalid_transform`.

## Solver semantics

- Transforms are rigid: translation plus a normalized quaternion. The UI may
  show Euler degrees, but the stored value is a quaternion.
- A fixed instance is a root. If a connected component has no fixed instance,
  its first instance is treated as the root for solving.
- `faceCoincident`: the two anchors must be faces. The child anchor's world
  direction is opposite the parent's; its world position is the parent anchor
  position plus `offset` along the parent's world direction.
- `coaxial`: the two anchors must be axes. The child axis points the same way
  as the parent axis; its world position is the parent anchor position plus
  `offset` along the parent's world direction.
- The solver walks constraints from each root, computes the child transform,
  and verifies already-placed instances. A cycle or conflicting fixed
  instances is a `constraint_conflict`; the command is rejected and nothing is
  persisted.
- Adding a constraint solves before committing. Changing a transform or fixed
  flag also solves before committing. Removing an instance removes its
  constraints. Removing a constraint leaves transforms where they are.
- The first instance added to an assembly is fixed. New instances get a small
  row offset so they do not all sit at the origin.

## Seed anchors

The seed parts get a few useful anchors; new parts get default anchors:

- `top` face at `[0, 0, 0]` with direction `[0, 0, 1]`
- `bottom` face at `[0, 0, 0]` with direction `[0, 0, -1]`
- `axis-x` axis at `[0, 0, 0]` with direction `[1, 0, 0]`
- `axis-z` axis at `[0, 0, 0]` with direction `[0, 0, 1]`

Seed anchors may use more meaningful positions (for example the chassis top
face at z = 4 mm and the wheel axis along X). Anchors are predefined in this
iteration; editing anchors is later work.

## UI expectations

- Opening an assembly shows its instances at their stored transforms in the
  Three.js viewport. Selecting an instance highlights it.
- A dedicated `装配` tool-window tab lets the user add a project part, select an
  instance, edit its translation and Euler rotation, toggle fixed, remove it,
  add/remove constraints and see errors.
- The viewport offers a move/rotate gizmo for the selected instance. Fixed or
  constrained instances are positioned by the solver; the UI should make that
  clear rather than silently snapping without explanation.
- All mutations go through the typed backend wrappers and replace the snapshot.
  Tabs and selection are UI state; instances and constraints are project data.
