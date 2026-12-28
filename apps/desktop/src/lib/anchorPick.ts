import * as THREE from "three";
import { anchorKindForConstraint } from "./assembly";
import type { Anchor, Assembly, AssemblyInstance, ConstraintKind, Part } from "./types";

// Anchor picking for assembly constraints. The viewport keeps its instance
// groups in Rust millimetre coordinates (Z-up), so anchor positions/directions
// are exactly the part-local values transformed by the instance's rigid
// transform — the same convention the Rust solver uses.

export interface PickedAnchor {
  instanceId: string;
  anchorId: string;
}

export interface ConstraintPickState {
  kind: ConstraintKind;
  a?: PickedAnchor | null;
  offset?: number;
}

export interface ResolvedAnchor {
  instanceId: string;
  anchor: Anchor;
  /** Anchor position in world (millimetre) coordinates. */
  worldPosition: THREE.Vector3;
  /** Normalized anchor direction in world coordinates. */
  worldDirection: THREE.Vector3;
}

/** World-space marker size: large enough to click at assembly scale. */
export const ANCHOR_MARKER_RADIUS = 5;
/** Screen-space click tolerance around a projected anchor marker (CSS px). */
export const ANCHOR_SCREEN_THRESHOLD = 22;
/** Marker colour for a candidate anchor; the chosen A anchor is brighter. */
export const ANCHOR_MARKER_COLOR = 0xffc65c;
export const ANCHOR_SELECTED_COLOR = 0x5ef0c6;

/** All anchors of an instance usable for the given constraint kind. */
export function anchorsForInstance(
  instance: AssemblyInstance,
  partsById: Map<string, Part>,
  kind: ConstraintKind,
): Anchor[] {
  const part = partsById.get(instance.partId);
  if (!part) {
    return [];
  }
  const wanted = anchorKindForConstraint(kind);
  return part.anchors.filter((anchor) => anchor.kind === wanted);
}

/**
 * Anchor position + direction after applying the instance's rigid transform.
 * Matches `solver.rs` (rotation + translation of the part-local vectors).
 */
export function worldAnchor(
  instance: AssemblyInstance,
  anchor: Anchor,
  group?: THREE.Object3D,
): ResolvedAnchor | null {
  const position = new THREE.Vector3(...anchor.position);
  const direction = new THREE.Vector3(...anchor.direction);
  if (
    !position.toArray().every(Number.isFinite) ||
    !direction.toArray().every(Number.isFinite) ||
    direction.lengthSq() < 1e-12
  ) {
    return null;
  }
  direction.normalize();
  if (group) {
    group.updateWorldMatrix(true, false);
    position.applyMatrix4(group.matrixWorld);
    direction.transformDirection(group.matrixWorld).normalize();
  } else {
    const quaternion = new THREE.Quaternion(...instance.transform.rotation);
    if (quaternion.lengthSq() < 1e-12) {
      quaternion.identity();
    } else {
      quaternion.normalize();
    }
    position.applyQuaternion(quaternion);
    position.add(new THREE.Vector3(...instance.transform.translation));
    direction.applyQuaternion(quaternion).normalize();
  }
  return {
    instanceId: instance.id,
    anchor,
    worldPosition: position,
    worldDirection: direction,
  };
}

/** Resolve every pickable anchor of an assembly (for marker rendering / picking). */
export function resolvePickAnchors(
  assembly: Assembly,
  partsById: Map<string, Part>,
  kind: ConstraintKind,
  groups?: Map<string, THREE.Object3D>,
): ResolvedAnchor[] {
  const result: ResolvedAnchor[] = [];
  for (const instance of assembly.instances) {
    for (const anchor of anchorsForInstance(instance, partsById, kind)) {
      const resolved = worldAnchor(instance, anchor, groups?.get(instance.id));
      if (resolved) {
        result.push(resolved);
      }
    }
  }
  return result;
}

interface ScreenAnchor extends ResolvedAnchor {
  screenX: number;
  screenY: number;
}

function projectAnchor(
  anchor: ResolvedAnchor,
  camera: THREE.PerspectiveCamera,
  rect: DOMRect,
): ScreenAnchor | null {
  const projected = anchor.worldPosition.clone().project(camera);
  // Behind camera / outside the near-far clip range.
  if (projected.z < -1 || projected.z > 1) {
    return null;
  }
  return {
    ...anchor,
    screenX: rect.left + ((projected.x + 1) / 2) * rect.width,
    screenY: rect.top + ((1 - projected.y) / 2) * rect.height,
  };
}

/**
 * Choose an anchor for a raycast click:
 *  1. Prefer the nearest marker within the screen-space threshold (projected
 *     anchor position), so overlapping or co-located anchors remain clickable.
 *  2. Otherwise, if a model mesh was hit, pick the closest anchor of the
 *     required kind on that instance, ranked by distance to the hit point and
 *     alignment between the surface normal and the anchor's world direction.
 *  3. Fall back to the closest visible anchor along the ray.
 */
export function pickAnchorForClick(options: {
  anchors: ResolvedAnchor[];
  camera: THREE.PerspectiveCamera;
  rect: DOMRect;
  clientX: number;
  clientY: number;
  raycaster: THREE.Raycaster;
  meshHits: THREE.Intersection[];
}): PickedAnchor | null {
  const { anchors, camera, rect, clientX, clientY, raycaster, meshHits } = options;
  if (anchors.length === 0 || rect.width === 0 || rect.height === 0) {
    return null;
  }

  const screenAnchors = anchors
    .map((anchor) => projectAnchor(anchor, camera, rect))
    .filter((entry): entry is ScreenAnchor => entry !== null);

  // 1. Screen-space marker preference (nearest to the pointer).
  let nearestMarker: ScreenAnchor | null = null;
  let nearestMarkerDistance = ANCHOR_SCREEN_THRESHOLD;
  for (const entry of screenAnchors) {
    const distance = Math.hypot(clientX - entry.screenX, clientY - entry.screenY);
    if (distance <= nearestMarkerDistance) {
      nearestMarker = entry;
      nearestMarkerDistance = distance;
    }
  }
  if (nearestMarker) {
    return { instanceId: nearestMarker.instanceId, anchorId: nearestMarker.anchor.id };
  }

  const ray = raycaster.ray;

  // 2. Mesh-hit driven selection on the clicked instance.
  const meshHit = meshHits.find(
    (hit) => typeof hit.object.userData.instanceId === "string",
  );
  if (meshHit) {
    const instanceId = meshHit.object.userData.instanceId as string;
    const normal = meshHit.face
      ? meshHit.face.normal
          .clone()
          .transformDirection(meshHit.object.matrixWorld)
          .normalize()
      : null;
    const candidates = anchors.filter((entry) => entry.instanceId === instanceId);
    if (candidates.length > 0) {
      let best: ResolvedAnchor | null = null;
      let bestScore = Infinity;
      for (const entry of candidates) {
        const distance = entry.worldPosition.distanceTo(meshHit.point);
        const alignment = normal ? entry.worldDirection.dot(normal) : 0;
        // A face pointing the same way as the clicked surface is preferred;
        // distance still dominates for co-located anchors.
        const score = distance * (1 - Math.max(alignment, 0) * 0.35);
        if (score < bestScore) {
          bestScore = score;
          best = entry;
        }
      }
      if (best) {
        return { instanceId, anchorId: best.anchor.id };
      }
    }
  }

  // 3. Fall back to the anchor closest to the picking ray.
  let bestRay: ResolvedAnchor | null = null;
  let bestPerpendicular = Infinity;
  for (const entry of anchors) {
    const perpendicular = ray.distanceToPoint(entry.worldPosition);
    if (perpendicular < bestPerpendicular) {
      bestPerpendicular = perpendicular;
      bestRay = entry;
    }
  }
  return bestRay ? { instanceId: bestRay.instanceId, anchorId: bestRay.anchor.id } : null;
}
