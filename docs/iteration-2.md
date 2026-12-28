# Iteration 2 — Manual assembly

This iteration adds the first real assembly loop. It is deliberately manual:
the user adds parts, moves and rotates them, fixes the root, and adds face-fit
or coaxial constraints. AI is not involved.

## Delivered

- **Assembly domain:** parts now carry anchors; assemblies carry positioned
  instances (`partId`, translation, quaternion, fixed) and constraints.
- **Solver:** a pure-Rust rigid-transform solver in `crates/d2e-core/src/solver.rs`.
  Fixed instances are roots; a component without one uses its first instance.
  It supports `faceCoincident` (face anchors, facing each other) and `coaxial`
  (axis anchors, same direction), both with an offset along the parent anchor.
  Cycles, inconsistent fixed roots and conflicts reject the mutation without
  changing memory or disk.
- **Commands:** `add_assembly_instance`, `remove_assembly_instance`,
  `set_instance_transform`, `set_instance_fixed`, `add_assembly_constraint`,
  `remove_assembly_constraint`. All return a fresh `AppSnapshot`; existing
  commands are unchanged.
- **界面：** 右侧新增 `装配` 工具页。可以从当前项目添加零件、选择实例、切换固定、
  输入平移与 XYZ 欧拉角旋转、移除实例和约束、添加面贴合或同轴约束。视口按
  实例变换渲染占位几何，支持点击选中及移动/旋转手柄；受约束的非固定实例会
  明确提示由求解器定位并禁用直接编辑。
- **Persistence:** workspace format is now version 2. Existing version-1
  workspaces are migrated in place: `partIds` become instances, the first is
  fixed, instances are laid out in a row and missing anchors get defaults. A v1
  file remains untouched until migration has solved and saved successfully.
- **Fresh seed:** the RC project's `底盘总成` has five instances, with the
  chassis fixed and a face-fit constraint locating the battery tray on the
  chassis. Migrated v1 workspaces start without constraints.

## How to use

1. Open the `底盘总成` assembly from the project explorer.
2. The right tool window switches to `装配`.
3. Add a part, or select an existing instance in the list/viewport.
4. Move a fixed or unconstrained instance with the 移动/旋转 gizmo or the
   numeric fields and `应用`.
5. Toggle `固定` as needed, then add a `面贴合` / `同轴` constraint from the
   form below the constraint list. Choose the two instances, the two anchors
   and the offset.
6. Changes are saved automatically; close and reopen the app to see the
   assembled state again.

## Semantics and current limits

- Rigid transforms only; no revolute/slider joints, limits, or kinematic
  simulation. Any constraint cycle is rejected as a conflict, including a
  redundant consistent cycle.
- A constrained non-fixed instance is driven by the solver. Remove its
  constraint or fix it explicitly before adjusting it directly. A fixed
  instance can be moved; solver-driven children follow.
- Roll around the anchor axis is not user-controllable yet. Orientation uses
  the minimal rotation that aligns the child anchor with the required world
  direction.
- Anchors are predefined per part in this iteration; there is no anchor
  editor yet.
- Geometry remains deterministic placeholder geometry, not Sculta output.
  AI, drawings, BOM and exports are still later work.

## Verification

- `pnpm typecheck` passed.
- `cargo fmt --all -- --check` passed.
- `cargo test --workspace` passed (48 Rust tests, including solver, migration,
  validation, conflict rollback and persistence).
- `pnpm desktop:build` produced the executable and NSIS installer.
- The release app launched against the existing v1 workspace, migrated it to
  v2, opened `底盘总成`, added and displayed a coaxial constraint, and disabled
  gizmo editing for the solver-driven instance as designed. The workspace file
  showed the migrated instances and persisted state.
