import { Euler, MathUtils, Quaternion } from "three";
import type {
  Anchor,
  AnchorKind,
  Assembly,
  AssemblyInstance,
  ConstraintKind,
  Part,
} from "./types";

// Pure helpers for the manual assembly UI. Everything here is derived from the
// Rust snapshot; nothing in this module mutates domain data.

export const CONSTRAINT_KINDS: readonly ConstraintKind[] = [
  "faceCoincident",
  "coaxial",
  "pointCoincident",
];

export const CONSTRAINT_KIND_LABELS: Record<ConstraintKind, string> = {
  faceCoincident: "面贴合",
  coaxial: "同轴",
  pointCoincident: "点重合",
};

export const ANCHOR_KIND_LABELS: Record<AnchorKind, string> = {
  face: "面",
  axis: "轴",
  point: "点",
};

/**
 * Shown in both the tool window and the viewport whenever an instance is a
 * non-fixed child of a constraint: the solver owns its transform, so neither
 * the number fields nor the gizmo may move it directly.
 */
export const CONSTRAINED_INSTANCE_NOTE =
  "该实例受约束驱动，不能直接编辑或拖动。请先移除相关约束，或将其设为固定后再调整。";

export function isConstraintKind(value: string): value is ConstraintKind {
  return (
    value === "faceCoincident" ||
    value === "coaxial" ||
    value === "pointCoincident"
  );
}

export function constraintKindLabel(kind: string): string {
  return isConstraintKind(kind) ? CONSTRAINT_KIND_LABELS[kind] : kind;
}

/** The anchor kind a constraint consumes: faces / axes / points. */
export function anchorKindForConstraint(kind: ConstraintKind): AnchorKind {
  if (kind === "faceCoincident") {
    return "face";
  }
  if (kind === "coaxial") {
    return "axis";
  }
  return "point";
}

/** Anchors of a part usable for a constraint kind (undefined part → none). */
export function anchorsForConstraint(part: Part | undefined, kind: ConstraintKind): Anchor[] {
  if (!part) {
    return [];
  }
  const wanted = anchorKindForConstraint(kind);
  return part.anchors.filter((anchor) => anchor.kind === wanted);
}

export function anchorKindLabel(kind: string): string {
  return kind in ANCHOR_KIND_LABELS ? ANCHOR_KIND_LABELS[kind as AnchorKind] : kind;
}

export function instanceConstraintCount(assembly: Assembly, instanceId: string): number {
  let count = 0;
  for (const constraint of assembly.constraints) {
    if (constraint.aInstanceId === instanceId || constraint.bInstanceId === instanceId) {
      count += 1;
    }
  }
  return count;
}

/**
 * A non-fixed instance referenced by any constraint is positioned by the
 * solver; a fixed instance is always a root the user may move directly.
 */
export function isInstanceDriven(assembly: Assembly, instance: AssemblyInstance): boolean {
  if (instance.fixed) {
    return false;
  }
  return assembly.constraints.some(
    (constraint) =>
      constraint.aInstanceId === instance.id || constraint.bInstanceId === instance.id,
  );
}

/** Compact display number: at most `digits` decimals, no "-0", no trailing zeros. */
export function formatNumber(value: number, digits = 3): string {
  if (!Number.isFinite(value)) {
    return "—";
  }
  const rounded = Number(value.toFixed(digits));
  return Object.is(rounded, -0) ? "0" : String(rounded);
}

/** Strict numeric field parser: empty / whitespace / NaN / Infinity are rejected. */
export function parseFiniteNumber(text: string): number | null {
  const trimmed = text.trim();
  if (trimmed === "") {
    return null;
  }
  const value = Number(trimmed);
  return Number.isFinite(value) ? value : null;
}

export interface EulerDegrees {
  x: number;
  y: number;
  z: number;
}

/**
 * Stored quaternion (x, y, z, w) → XYZ Euler angles in degrees.
 * Three.js applies the axes in the order X, then Y, then Z for "XYZ".
 */
export function quaternionToEulerDegrees(rotation: readonly number[]): EulerDegrees {
  const [x = 0, y = 0, z = 0, w = 1] = rotation;
  const quaternion = new Quaternion(x, y, z, w);
  if (quaternion.lengthSq() < 1e-12) {
    quaternion.identity();
  } else {
    quaternion.normalize();
  }
  const euler = new Euler().setFromQuaternion(quaternion, "XYZ");
  return {
    x: MathUtils.radToDeg(euler.x),
    y: MathUtils.radToDeg(euler.y),
    z: MathUtils.radToDeg(euler.z),
  };
}

/** XYZ Euler angles in degrees → normalized quaternion (x, y, z, w). */
export function eulerDegreesToQuaternion(
  degrees: EulerDegrees,
): [number, number, number, number] {
  const euler = new Euler(
    MathUtils.degToRad(degrees.x),
    MathUtils.degToRad(degrees.y),
    MathUtils.degToRad(degrees.z),
    "XYZ",
  );
  const quaternion = new Quaternion().setFromEuler(euler).normalize();
  return [quaternion.x, quaternion.y, quaternion.z, quaternion.w];
}
