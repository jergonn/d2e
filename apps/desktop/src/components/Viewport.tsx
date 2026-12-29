import { useEffect, useMemo, useRef, useState } from "react";
import * as THREE from "three";
import { GLTFLoader } from "three/examples/jsm/loaders/GLTFLoader.js";
import { OrbitControls } from "three/examples/jsm/controls/OrbitControls.js";
import { TransformControls } from "three/examples/jsm/controls/TransformControls.js";
import {
  ANCHOR_MARKER_COLOR,
  ANCHOR_MARKER_RADIUS,
  ANCHOR_SELECTED_COLOR,
  pickAnchorForClick,
  resolvePickAnchors,
  type ConstraintPickState,
  type PickedAnchor,
} from "../lib/anchorPick";
import { CONSTRAINED_INSTANCE_NOTE, isInstanceDriven } from "../lib/assembly";
import { describeBackendError, readPartGlb } from "../lib/backend";
import type { AppSettings } from "../lib/settings";
import { shortcutLabel } from "../lib/shortcuts";
import type {
  Assembly,
  AssemblyInstance,
  ConstraintKind,
  Part,
  PartGeometryView,
  Transform,
} from "../lib/types";
import type {
  ViewCommand,
  ViewPreset,
  ViewportController,
  ViewportControllerRef,
} from "../lib/viewControl";
import type { AssetKind } from "../lib/workbench";
import { AlertIcon, EyeOffIcon } from "./icons";
import SceneContextMenu from "./SceneContextMenu";

/**
 * Three.js viewport for part previews and manual assemblies.
 *
 * When the active part has a `PartGeometryView`, its real GLB is read through
 * `read_part_glb`, parsed with GLTFLoader and shown instead of the placeholder
 * (assembly instances of that part get scaled real geometry; parts without
 * geometry keep the deterministic placeholder archetype). For an assembly tab
 * every instance is drawn at its stored rigid transform (translation +
 * quaternion); fixed/unconstrained instances get a TransformControls gizmo
 * whose drag end is committed through `set_instance_transform`. Constrained
 * non-fixed instances are solver-driven and never receive a gizmo.
 */

type ShapeKind = "plate" | "tray" | "box" | "cylinder";
type Tone = "dark" | "light";
type GizmoMode = "translate" | "rotate";

interface SceneMenuState {
  x: number;
  y: number;
  instanceId: string | null;
}

const SHAPE_ORDER: readonly ShapeKind[] = ["plate", "tray", "box", "cylinder"];
const SHAPE_LABELS: Record<ShapeKind, string> = {
  plate: "板件",
  tray: "托盘",
  box: "箱体",
  cylinder: "圆柱",
};
const MODEL_COLORS = [
  "#4f8ff7",
  "#3fae9a",
  "#e0a03f",
  "#b77bdc",
  "#e07a63",
  "#4fa9d8",
  "#8aa85a",
];

/** Colour of the selected-instance box helper and gizmo. */
const HIGHLIGHT_COLOR = 0x7ea8ff;
const HIGHLIGHT_EDGE = "#a8c4ff";
const HIGHLIGHT_EMISSIVE = 0x4f8ff7;

/**
 * Assembly transforms are stored in millimetres (Rust row spacing is 40 mm).
 * The placeholder archetypes are authored as ~2-unit "icons", so only the
 * placeholder body inside an instance group is scaled up; the instance
 * group's position/quaternion stay exactly the stored translation/quaternion.
 */
const ASSEMBLY_PLACEHOLDER_SCALE = 8;
/** Sculta GLB coordinates are metres; the viewport draws in millimetres. */
const GLB_MM_SCALE = 1000;
/** Matches the backend's bounded `read_part_glb` response (64 MiB). */
const MAX_GLB_BYTES = 64 * 1024 * 1024;
/** glTF is Y-up; rotate +90° about X so model +Y becomes workspace +Z (Z-up). */
const GLB_Y_UP_TO_Z_UP = Math.PI / 2;
/** Part-tab grid for the placeholder preview. */
const PART_GRID_SIZE = 24;
const PART_GRID_DIVISIONS = 24;
/** Reference grid / axes extent for millimetre-scale assemblies. */
const ASSEMBLY_GRID_SIZE = 400;
const ASSEMBLY_GRID_DIVISIONS = 40;
const ASSEMBLY_AXES_SIZE = 30;
const DEFAULT_VIEW_DIRECTION = new THREE.Vector3(0.58, 0.5, 0.86).normalize();
const EMPTY_HIDDEN_SET: ReadonlySet<string> = new Set<string>();

interface TonePalette {
  background: string;
  gridCenter: string;
  gridLine: string;
  hemiSky: string;
  hemiGround: string;
  hemiIntensity: number;
  keyColor: string;
  keyIntensity: number;
  rimColor: string;
  rimIntensity: number;
  edgeColor: string;
  edgeOpacity: number;
}

const TONES: Record<Tone, TonePalette> = {
  dark: {
    background: "#101720",
    gridCenter: "#3c5d80",
    gridLine: "#233447",
    hemiSky: "#d7e6ff",
    hemiGround: "#0a1017",
    hemiIntensity: 1.05,
    keyColor: "#fff4e4",
    keyIntensity: 2.2,
    rimColor: "#7ea7e3",
    rimIntensity: 0.85,
    edgeColor: "#0a1119",
    edgeOpacity: 0.5,
  },
  light: {
    background: "#eef1f6",
    gridCenter: "#a6b4c9",
    gridLine: "#ced6e2",
    hemiSky: "#ffffff",
    hemiGround: "#b9c4d3",
    hemiIntensity: 1.25,
    keyColor: "#ffffff",
    keyIntensity: 2.0,
    rimColor: "#b8cdee",
    rimIntensity: 0.65,
    edgeColor: "#1b2737",
    edgeOpacity: 0.34,
  },
};

export interface ViewportItem {
  kind: AssetKind;
  id: string;
  name: string;
}

interface ViewportProps {
  item: ViewportItem;
  assembly: Assembly | null;
  parts: Part[];
  /** Successful Sculta geometries of the active project. */
  geometries: PartGeometryView[];
  selectedInstanceId: string | null;
  /** View-only hidden instance ids for this assembly tab. */
  hiddenInstanceIds: readonly string[];
  busy: boolean;
  viewportControllerRef: ViewportControllerRef;
  /** When non-null, the viewport shows anchor markers and picks constraint anchors. */
  constraintPick: ConstraintPickState | null;
  /** Emitted for each picked anchor (first = A, second = B). */
  onPickAnchor: (pick: PickedAnchor) => void;
  onCancelConstraintPick: () => void;
  onSelectInstance: (instanceId: string | null) => void;
  onHiddenInstanceIdsChange: (hiddenIds: string[]) => void;
  onCommitTransform: (
    assemblyId: string,
    instanceId: string,
    translation: [number, number, number],
    rotation: [number, number, number, number],
  ) => Promise<string | null>;
  settings: AppSettings;
  tone: Tone;
}

function hashString(input: string): number {
  let hash = 2166136261;
  for (let index = 0; index < input.length; index += 1) {
    hash ^= input.charCodeAt(index);
    hash = Math.imul(hash, 16777619);
  }
  return hash >>> 0;
}

function seedFor(hash: number, index: number): number {
  return (hash ^ Math.imul(index + 1, 0x9e3779b1)) >>> 0;
}

function shapeFromHash(hash: number, index: number): ShapeKind {
  return SHAPE_ORDER[(hash + index) % SHAPE_ORDER.length];
}

function colorFromHash(hash: number, index: number): string {
  return MODEL_COLORS[((hash >>> 4) + index) % MODEL_COLORS.length];
}

interface BuiltBody {
  group: THREE.Group;
  height: number;
}

function addSolid(
  group: THREE.Group,
  geometry: THREE.BufferGeometry,
  material: THREE.Material,
  edgeMaterial: THREE.LineBasicMaterial,
  x: number,
  y: number,
  z: number,
): THREE.Mesh {
  const mesh = new THREE.Mesh(geometry, material);
  mesh.position.set(x, y, z);
  const edges = new THREE.LineSegments(new THREE.EdgesGeometry(geometry, 32), edgeMaterial);
  edges.userData.isEdge = true;
  mesh.add(edges);
  group.add(mesh);
  return mesh;
}

/** Build one placeholder body standing on the local origin (y = 0). */
function createBody(
  shape: ShapeKind,
  seed: number,
  color: string,
  edgeMaterial: THREE.LineBasicMaterial,
): BuiltBody {
  const group = new THREE.Group();
  const baseColor = new THREE.Color(color);
  const bodyMaterial = new THREE.MeshStandardMaterial({
    color: baseColor,
    roughness: 0.44,
    metalness: 0.2,
  });
  const detailMaterial = new THREE.MeshStandardMaterial({
    color: baseColor.clone().multiplyScalar(0.72),
    roughness: 0.52,
    metalness: 0.26,
  });

  const addBox = (
    width: number,
    height: number,
    depth: number,
    x: number,
    y: number,
    z: number,
    material: THREE.Material = bodyMaterial,
  ) =>
    addSolid(group, new THREE.BoxGeometry(width, height, depth), material, edgeMaterial, x, y, z);

  const addCylinder = (
    radius: number,
    height: number,
    x: number,
    y: number,
    z: number,
    material: THREE.Material = bodyMaterial,
    segments = 36,
  ) =>
    addSolid(
      group,
      new THREE.CylinderGeometry(radius, radius, height, segments),
      material,
      edgeMaterial,
      x,
      y,
      z,
    );

  const variant = seed % 5;
  let height = 1;
  let width = 2;
  let depth = 2;

  switch (shape) {
    case "plate": {
      width = 2.35 + variant * 0.11;
      depth = 1.45 + ((seed >>> 3) % 4) * 0.12;
      const thickness = 0.22 + ((seed >>> 6) % 3) * 0.04;
      addBox(width, thickness, depth, 0, thickness / 2, 0);
      addBox(width * 0.46, 0.05, depth * 0.44, 0, thickness + 0.025, 0, detailMaterial);
      const cornerX = width / 2 - 0.28;
      const cornerZ = depth / 2 - 0.26;
      for (const signX of [-1, 1]) {
        for (const signZ of [-1, 1]) {
          addCylinder(
            0.105,
            0.04,
            signX * cornerX,
            thickness + 0.02,
            signZ * cornerZ,
            detailMaterial,
            20,
          );
        }
      }
      height = thickness + 0.05;
      break;
    }
    case "tray": {
      width = 2.3 + variant * 0.12;
      depth = 1.6 + ((seed >>> 3) % 4) * 0.1;
      const base = 0.18;
      const wall = 0.4 + ((seed >>> 6) % 3) * 0.06;
      const wallThickness = 0.12;
      addBox(width, base, depth, 0, base / 2, 0);
      addBox(width, wall, wallThickness, 0, base + wall / 2, depth / 2 - wallThickness / 2);
      addBox(width, wall, wallThickness, 0, base + wall / 2, -(depth / 2 - wallThickness / 2));
      addBox(wallThickness, wall, depth - wallThickness * 2, width / 2 - wallThickness / 2, base + wall / 2, 0);
      addBox(wallThickness, wall, depth - wallThickness * 2, -(width / 2 - wallThickness / 2), base + wall / 2, 0);
      height = base + wall;
      break;
    }
    case "box": {
      width = 1.7 + variant * 0.1;
      depth = 1.45 + ((seed >>> 5) % 3) * 0.1;
      const bodyHeight = 1.25 + ((seed >>> 3) % 4) * 0.12;
      addBox(width, bodyHeight, depth, 0, bodyHeight / 2, 0);
      addBox(width * 0.84, 0.12, depth * 0.84, 0, bodyHeight + 0.06, 0, detailMaterial);
      addBox(width * 0.7, bodyHeight * 0.46, 0.05, 0, bodyHeight * 0.47, depth / 2 + 0.02, detailMaterial);
      height = bodyHeight + 0.12;
      break;
    }
    case "cylinder": {
      width = 1.84 + variant * 0.1;
      depth = width;
      const radius = 0.78 + variant * 0.05;
      const bodyHeight = 1.35 + ((seed >>> 4) % 4) * 0.1;
      const flange = 0.14;
      addCylinder(radius + 0.09, flange, 0, flange / 2, 0, bodyMaterial, 40);
      addCylinder(radius, bodyHeight, 0, flange + bodyHeight / 2, 0, bodyMaterial, 40);
      addCylinder(radius * 0.52, 0.16, 0, flange + bodyHeight + 0.08, 0, detailMaterial, 32);
      height = flange + bodyHeight + 0.16;
      break;
    }
  }

  group.userData.footprint = { width, depth };
  return { group, height };
}

interface PreviewModel {
  model: THREE.Group;
  maxHeight: number;
  halfWidth: number;
  halfDepth: number;
}

/** Deterministic placeholder preview for a part tab (unchanged behaviour). */
function buildPartPreview(
  name: string,
  edgeMaterial: THREE.LineBasicMaterial,
): PreviewModel {
  const hash = hashString(name);
  const shape = shapeFromHash(hash, 0);
  const body = createBody(shape, seedFor(hash, 0), colorFromHash(hash, 0), edgeMaterial);
  const model = new THREE.Group();
  model.add(body.group);
  const footprint = body.group.userData.footprint as { width: number; depth: number };
  return {
    model,
    maxHeight: body.height,
    halfWidth: footprint.width / 2 + 0.35,
    halfDepth: footprint.depth / 2 + 0.35,
  };
}

function createGrid(
  palette: TonePalette,
  size = 24,
  divisions = 24,
): THREE.GridHelper {
  const grid = new THREE.GridHelper(size, divisions, palette.gridCenter, palette.gridLine);
  const material = grid.material as THREE.LineBasicMaterial;
  material.transparent = true;
  material.opacity = 0.8;
  material.depthWrite = false;
  grid.renderOrder = -1;
  return grid;
}

/** Dispose one material, optionally releasing the textures it references. */
function disposeMaterial(material: THREE.Material, includeTextures: boolean): void {
  if (includeTextures) {
    for (const value of Object.values(material as unknown as Record<string, unknown>)) {
      if (value instanceof THREE.Texture) {
        value.dispose();
      }
    }
    // Shader materials may keep textures in uniform values.
    const uniforms = (material as THREE.ShaderMaterial).uniforms;
    if (uniforms && typeof uniforms === "object") {
      for (const uniform of Object.values(uniforms)) {
        const value = (uniform as { value?: unknown } | null)?.value;
        if (value instanceof THREE.Texture) {
          value.dispose();
        }
      }
    }
  }
  material.dispose();
}

/** Dispose every geometry and material reachable from a scene/object subtree. */
function disposeObject(root: THREE.Object3D, includeTextures = false): void {
  const geometries = new Set<THREE.BufferGeometry>();
  const materials = new Set<THREE.Material>();
  root.traverse((object) => {
    const renderable = object as THREE.Object3D & {
      geometry?: THREE.BufferGeometry;
      material?: THREE.Material | THREE.Material[];
    };
    if (renderable.geometry) {
      geometries.add(renderable.geometry);
    }
    if (renderable.material) {
      if (Array.isArray(renderable.material)) {
        renderable.material.forEach((material) => materials.add(material));
      } else {
        materials.add(renderable.material);
      }
    }
  });
  geometries.forEach((geometry) => geometry.dispose());
  materials.forEach((material) => disposeMaterial(material, includeTextures));
}

// ------------------------------------------------------------ real Sculta GLB

/** Parsed GLB owned by the per-viewport cache (`partId` → scene). */
interface CachedGlb {
  /** Geometry-view fingerprint the scene was read for. */
  signature: string;
  scene: THREE.Group;
}

/** UI state of one part's GLB load (drives loading/error overlays). */
interface GlbState {
  status: "loading" | "loaded" | "error";
  signature: string;
  message?: string;
}

interface PendingGlb {
  signature: string;
  cancelled: boolean;
}

const NO_GEOMETRIES: PartGeometryView[] = [];

/**
 * Fingerprint of a geometry view. The contract has no script hash on the view,
 * so reload when any reported field changes; regenerating an identical recipe
 * with identical stats leaves the already-loaded identical GLB in place.
 */
function geometrySignature(geometry: PartGeometryView): string {
  return [
    geometry.glb,
    geometry.scriptPath,
    geometry.scultaVersion,
    geometry.triangles,
    geometry.vertices,
    geometry.faces,
    geometry.volume ?? "null",
    geometry.size ? geometry.size.join("x") : "null",
    geometry.watertight ? "1" : "0",
  ].join("|");
}

function lookupCachedGlb(
  cache: Map<string, CachedGlb>,
  partId: string,
  geometry: PartGeometryView,
): CachedGlb | null {
  const entry = cache.get(partId);
  return entry && entry.signature === geometrySignature(geometry) ? entry : null;
}

/** Validate the raw `number[]` returned by `read_part_glb` and build its buffer. */
function glbBytesToArrayBuffer(bytes: number[]): ArrayBuffer {
  if (!Array.isArray(bytes)) {
    throw new Error("桌面后端返回的 GLB 数据不是字节数组。");
  }
  if (bytes.length === 0) {
    throw new Error("GLB 数据为空。");
  }
  if (bytes.length > MAX_GLB_BYTES) {
    throw new Error("GLB 数据超过 64 MiB 上限，无法在视口中加载。");
  }
  const buffer = new ArrayBuffer(bytes.length);
  const view = new Uint8Array(buffer);
  for (let index = 0; index < bytes.length; index += 1) {
    const value = bytes[index];
    view[index] = typeof value === "number" && Number.isFinite(value) ? value & 0xff : 0;
  }
  return buffer;
}

function parseGlbBuffer(buffer: ArrayBuffer): Promise<THREE.Group> {
  return new Promise((resolve, reject) => {
    let settled = false;
    try {
      const loader = new GLTFLoader();
      loader.parse(
        buffer,
        "",
        (gltf) => {
          if (settled) {
            return;
          }
          settled = true;
          resolve(gltf.scene);
        },
        (error: unknown) => {
          if (settled) {
            return;
          }
          settled = true;
          reject(error instanceof Error ? error : new Error("GLB 解析失败。"));
        },
      );
    } catch (error) {
      if (!settled) {
        settled = true;
        reject(error instanceof Error ? error : new Error("GLB 解析失败。"));
      }
    }
  });
}

/**
 * Sculta exports geometry-only GLBs. GLTFLoader's shared default material for
 * meshes without a material definition is metalness=1/roughness=1, which is
 * nearly black without an environment map; give those meshes a solid "steel"
 * look. Materials authored in the GLB are left exactly as loaded.
 */
function styleUnstyledScultaMaterials(root: THREE.Object3D): void {
  root.traverse((object) => {
    const mesh = object as THREE.Mesh;
    if (!(mesh as THREE.Mesh).isMesh) {
      return;
    }
    const material = mesh.material;
    if (!(material instanceof THREE.MeshStandardMaterial) || material.name !== "") {
      return;
    }
    material.color.set("#6f9fe3");
    material.metalness = 0.22;
    material.roughness = 0.46;
    material.emissive.set(0x000000);
    material.emissiveIntensity = 1;
    material.needsUpdate = true;
  });
}

/**
 * Clone a cached GLB scene for one render location. Geometries and textures
 * stay shared with the cache; materials are cloned per clone so selection
 * tinting only affects the instance that was picked.
 */
function cloneGlbForRender(source: THREE.Group, name: string): THREE.Group {
  const clone = source.clone(true);
  const materialCopies = new Map<THREE.Material, THREE.Material>();
  clone.name = name;
  clone.traverse((object) => {
    const mesh = object as THREE.Mesh;
    if (!(mesh as THREE.Mesh).isMesh) {
      return;
    }
    // GLTFLoader copies `extras` (Sculta surface tables) into userData; render
    // clones do not need that payload.
    mesh.userData = {};
    const duplicate = (material: THREE.Material): THREE.Material => {
      let copy = materialCopies.get(material);
      if (!copy) {
        copy = material.clone();
        materialCopies.set(material, copy);
      }
      return copy;
    };
    mesh.material = Array.isArray(mesh.material)
      ? mesh.material.map(duplicate)
      : duplicate(mesh.material);
  });
  return clone;
}

/**
 * Dispose a per-render GLB clone. Its materials are unique to the clone, but
 * geometries and textures are shared with the cache and stay alive there.
 */
function disposeRealClone(root: THREE.Object3D): void {
  const materials = new Set<THREE.Material>();
  root.traverse((object) => {
    const material = (object as THREE.Mesh).material as
      | THREE.Material
      | THREE.Material[]
      | undefined;
    if (!material) {
      return;
    }
    if (Array.isArray(material)) {
      material.forEach((entry) => materials.add(entry));
    } else {
      materials.add(material);
    }
  });
  materials.forEach((material) => material.dispose());
}

function formatMillimetres(value: number): string {
  if (!Number.isFinite(value)) {
    return "—";
  }
  return Number(value.toFixed(2)).toString();
}

function describeGeometrySize(geometry: PartGeometryView): string {
  return geometry.size
    ? `${geometry.size.map(formatMillimetres).join(" × ")} mm`
    : "尺寸未知";
}

// ----------------------------------------------------------- assembly scene state

interface InstanceHandle {
  instanceId: string;
  group: THREE.Group;
  partId: string;
  /** Part name the placeholder was built from; null when unresolved. */
  partName: string | null;
  /** Placeholder body currently attached (owned geometries/materials). */
  placeholder: THREE.Object3D | null;
  /** Real GLB clone currently attached (unique materials, cache-shared geometry). */
  real: THREE.Group | null;
  /**
   * What is currently attached: `real:<signature>`, `waiting:<signature>`,
   * `placeholder:<part name>` or `empty`.
   */
  appearanceKey: string;
  meshes: THREE.Mesh[];
  edgeMaterial: THREE.LineBasicMaterial | null;
}

interface SceneApi {
  scene: THREE.Scene;
  camera: THREE.PerspectiveCamera;
  renderer: THREE.WebGLRenderer;
  orbit: OrbitControls;
  transform: TransformControls;
  root: THREE.Group;
  instances: Map<string, InstanceHandle>;
  selectionBox: THREE.BoxHelper | null;
  palette: TonePalette;
  isAssembly: boolean;
  /** Instance currently being dragged in the gizmo (transform sync skips it). */
  draggingInstanceId: string | null;
  /** Membership key the camera was last framed for. */
  frameKey: string | null;
  grid: THREE.GridHelper;
  axes: THREE.AxesHelper;
  hemisphere: THREE.HemisphereLight;
  keyLight: THREE.DirectionalLight;
  rimLight: THREE.DirectionalLight;
  fillLight: THREE.DirectionalLight;
  /** Part tab only: placeholder preview group (hidden while real geometry shows). */
  placeholderGroup: THREE.Group | null;
  placeholderPreview: PreviewModel | null;
  /** Part tab only: real GLB clone currently shown. */
  partReal: { signature: string; object: THREE.Group } | null;
  /** Part tab camera key (placeholder vs. real signature) to avoid refitting. */
  partFrameKey: string | null;
  /** Grid spec used for the part tab's real geometry; null = placeholder grid. */
  partGridSpec: { size: number; divisions: number } | null;
  /** Anchor markers shown while a constraint pick is active. */
  anchorMarkers: THREE.Group;
  /** Sphere meshes tagged with their resolved anchor for raycast + highlighting. */
  anchorMarkerMeshes: THREE.Mesh[];
}

function applyInstanceTransform(group: THREE.Object3D, transform: Transform): void {
  const [x, y, z] = transform.translation;
  if (Number.isFinite(x) && Number.isFinite(y) && Number.isFinite(z)) {
    group.position.set(x, y, z);
  }
  const [qx, qy, qz, qw] = transform.rotation;
  if (
    Number.isFinite(qx) &&
    Number.isFinite(qy) &&
    Number.isFinite(qz) &&
    Number.isFinite(qw) &&
    qx * qx + qy * qy + qz * qz + qw * qw > 1e-12
  ) {
    group.quaternion.set(qx, qy, qz, qw).normalize();
  } else {
    group.quaternion.identity();
  }
}

/** Remove the placeholder or real GLB currently attached to a handle. */
function clearInstanceContent(handle: InstanceHandle): void {
  if (handle.placeholder) {
    handle.group.remove(handle.placeholder);
    disposeObject(handle.placeholder);
    handle.placeholder = null;
  }
  if (handle.real) {
    handle.group.remove(handle.real);
    disposeRealClone(handle.real);
    handle.real = null;
  }
  handle.meshes = [];
  handle.edgeMaterial = null;
  handle.appearanceKey = "";
}

/**
 * Reconcile one instance group's content with the latest geometry view:
 * - part with a geometry view → scaled real GLB once cached (never placeholder,
 *   even while the GLB is still loading or failed);
 * - part without geometry → existing deterministic placeholder;
 * - unresolved part → empty group.
 * The instance group itself is never recreated here, so a gizmo attachment and
 * a drag in progress keep referring to the same object.
 */
function refreshInstanceContent(
  api: SceneApi,
  handle: InstanceHandle,
  part: Part | undefined,
  geometry: PartGeometryView | undefined,
  cached: CachedGlb | null,
): void {
  const desiredKey = geometry
    ? cached
      ? `real:${cached.signature}`
      : `waiting:${geometrySignature(geometry)}`
    : part
      ? `placeholder:${part.name}`
      : "empty";
  if (handle.appearanceKey === desiredKey) {
    return;
  }
  clearInstanceContent(handle);

  const meshes: THREE.Mesh[] = [];
  if (geometry) {
    if (cached) {
      const real = cloneGlbForRender(cached.scene, `real:${handle.instanceId}`);
      // Workspace assembly transforms are stored in mm and the scene is Z-up;
      // Sculta GLB coordinates are metres and glTF Y-up. The wrapper converts
      // both so the instance group keeps the exact stored transform.
      real.scale.setScalar(GLB_MM_SCALE);
      real.rotation.x = GLB_Y_UP_TO_Z_UP;
      real.traverse((object) => {
        if ((object as THREE.Mesh).isMesh) {
          const mesh = object as THREE.Mesh;
          mesh.userData.instanceId = handle.instanceId;
          meshes.push(mesh);
        }
      });
      handle.group.add(real);
      handle.real = real;
    }
  } else if (part) {
    const hash = hashString(part.name);
    const shape = shapeFromHash(hash, 0);
    const edgeMaterial = new THREE.LineBasicMaterial({
      color: api.palette.edgeColor,
      transparent: true,
      opacity: api.palette.edgeOpacity,
      depthWrite: false,
    });
    const body = createBody(shape, seedFor(hash, 0), colorFromHash(hash, 0), edgeMaterial);
    // Placeholder bodies are authored Y-up standing on y = 0; rotate them to
    // stand on the XY ground plane along +Z, then size them to millimetre
    // anchors. The instance group itself keeps the exact stored transform.
    body.group.rotation.x = Math.PI / 2;
    body.group.scale.setScalar(ASSEMBLY_PLACEHOLDER_SCALE);
    handle.group.add(body.group);
    handle.placeholder = body.group;
    handle.edgeMaterial = edgeMaterial;
    body.group.traverse((object) => {
      if ((object as THREE.Mesh).isMesh) {
        const mesh = object as THREE.Mesh;
        mesh.userData.instanceId = handle.instanceId;
        meshes.push(mesh);
      }
    });
  }
  handle.meshes = meshes;
  handle.appearanceKey = desiredKey;
}

function createInstanceHandle(
  api: SceneApi,
  instance: AssemblyInstance,
  part: Part | undefined,
  geometryByPart: Map<string, PartGeometryView>,
  glbCache: Map<string, CachedGlb>,
): InstanceHandle {
  const group = new THREE.Group();
  group.name = `assembly-instance:${instance.id}`;
  const handle: InstanceHandle = {
    instanceId: instance.id,
    group,
    partId: instance.partId,
    partName: part?.name ?? null,
    placeholder: null,
    real: null,
    appearanceKey: "",
    meshes: [],
    edgeMaterial: null,
  };
  const geometry = geometryByPart.get(instance.partId);
  const cached = geometry ? lookupCachedGlb(glbCache, instance.partId, geometry) : null;
  refreshInstanceContent(api, handle, part, geometry, cached);
  applyInstanceTransform(group, instance.transform);
  api.root.add(group);
  api.instances.set(instance.id, handle);
  return handle;
}

function disposeInstanceHandle(api: SceneApi, instanceId: string): void {
  const handle = api.instances.get(instanceId);
  if (!handle) {
    return;
  }
  if (api.transform.object === handle.group) {
    api.transform.enabled = false;
    api.transform.detach();
  }
  api.root.remove(handle.group);
  clearInstanceContent(handle);
  api.instances.delete(instanceId);
}

/** Selected-instance feedback: emissive tint, bright edges and a box helper. */
function updateSelectionVisuals(
  api: SceneApi,
  selectedInstanceId: string | null,
  hiddenIds: ReadonlySet<string>,
): void {
  for (const [instanceId, handle] of api.instances) {
    const selected = instanceId === selectedInstanceId && !hiddenIds.has(instanceId);
    for (const mesh of handle.meshes) {
      const material = mesh.material;
      const materials = Array.isArray(material) ? material : [material];
      for (const entry of materials) {
        if (entry instanceof THREE.MeshStandardMaterial) {
          entry.emissive.set(selected ? HIGHLIGHT_EMISSIVE : 0x000000);
          entry.emissiveIntensity = selected ? 0.42 : 1;
        }
      }
    }
    if (handle.edgeMaterial) {
      handle.edgeMaterial.color.set(selected ? HIGHLIGHT_EDGE : api.palette.edgeColor);
      handle.edgeMaterial.opacity = selected
        ? Math.max(api.palette.edgeOpacity, 0.9)
        : api.palette.edgeOpacity;
    }
  }

  if (api.selectionBox) {
    api.scene.remove(api.selectionBox);
    api.selectionBox.geometry.dispose();
    (api.selectionBox.material as THREE.Material).dispose();
    api.selectionBox = null;
  }
  const selectedHandle = selectedInstanceId
    ? api.instances.get(selectedInstanceId)
    : undefined;
  if (
    selectedInstanceId !== null &&
    !hiddenIds.has(selectedInstanceId) &&
    selectedHandle &&
    selectedHandle.meshes.length > 0
  ) {
    const box = new THREE.BoxHelper(selectedHandle.group, HIGHLIGHT_COLOR);
    const material = box.material as THREE.LineBasicMaterial;
    material.transparent = true;
    material.opacity = 0.95;
    material.depthTest = false;
    box.renderOrder = 3;
    api.scene.add(box);
    api.selectionBox = box;
  }
}

function currentViewDirection(api: SceneApi): THREE.Vector3 {
  const offset = api.camera.position.clone().sub(api.orbit.target);
  if (offset.lengthSq() > 1e-10) {
    return offset.normalize();
  }
  return DEFAULT_VIEW_DIRECTION.clone();
}

function visibleAssemblyBounds(
  api: SceneApi,
  onlyInstanceId: string | null,
): THREE.Box3 {
  api.root.updateMatrixWorld(true);
  const bounds = new THREE.Box3();
  if (onlyInstanceId !== null) {
    const handle = api.instances.get(onlyInstanceId);
    if (handle && handle.group.visible && handle.meshes.length > 0) {
      bounds.expandByObject(handle.group);
    }
    return bounds;
  }
  for (const handle of api.instances.values()) {
    if (handle.group.visible && handle.meshes.length > 0) {
      bounds.expandByObject(handle.group);
    }
  }
  return bounds;
}

function viewDirectionFor(isAssembly: boolean, preset: ViewPreset): THREE.Vector3 {
  const directions: Record<ViewPreset, [number, number, number]> = isAssembly
    ? {
        isometric: [0.58, 0.5, 0.86],
        front: [0, -1, 0.04],
        back: [0, 1, 0.04],
        left: [-1, 0, 0.04],
        right: [1, 0, 0.04],
        top: [0, -0.06, 1],
        bottom: [0, -0.06, -1],
      }
    : {
        isometric: [0.58, 0.5, 0.86],
        front: [0, 0.06, 1],
        back: [0, 0.06, -1],
        left: [-1, 0.06, 0],
        right: [1, 0.06, 0],
        top: [0, 1, -0.06],
        bottom: [0, -1, -0.06],
      };
  const [x, y, z] = directions[preset];
  return new THREE.Vector3(x, y, z).normalize();
}

/**
 * Frame the visible assembly (or one instance) from a direction. Without an
 * explicit direction the current viewing angle is preserved so adding a part
 * or loading geometry does not snap a user who is inspecting the underside.
 */
function frameAssemblyView(
  api: SceneApi,
  options: { direction?: THREE.Vector3; onlyInstanceId?: string | null } = {},
): void {
  const { camera, orbit } = api;
  const bounds = visibleAssemblyBounds(api, options.onlyInstanceId ?? null);
  const target = new THREE.Vector3();
  let radius: number;
  if (bounds.isEmpty()) {
    target.set(0, 0.8, 0);
    radius = 2.1;
  } else {
    const sphere = bounds.getBoundingSphere(new THREE.Sphere());
    target.copy(sphere.center);
    radius = Math.max(sphere.radius, 0.9);
  }
  const verticalFov = THREE.MathUtils.degToRad(camera.fov);
  const horizontalFov =
    2 * Math.atan(Math.tan(verticalFov / 2) * Math.max(camera.aspect, 0.3));
  const fitFov = Math.min(verticalFov, horizontalFov);
  const distance = THREE.MathUtils.clamp(
    (radius / Math.sin(fitFov / 2)) * 1.12,
    4.6,
    500,
  );
  camera.near = Math.max(0.05, distance / 200);
  camera.far = Math.max(400, distance * 40);
  camera.updateProjectionMatrix();
  const viewDirection =
    options.direction && options.direction.lengthSq() > 1e-10
      ? options.direction.clone().normalize()
      : currentViewDirection(api);
  orbit.target.copy(target);
  camera.position.copy(target).addScaledVector(viewDirection, distance);
  orbit.minDistance = Math.max(1.2, distance * 0.14);
  orbit.maxDistance = Math.max(24, distance * 6);
  orbit.update();
}

/** Replace the part-tab grid (placeholder size or sized to the real model). */
function setPartGrid(
  api: SceneApi,
  spec: { size: number; divisions: number } | null,
  showGrid: boolean,
): void {
  api.scene.remove(api.grid);
  disposeObject(api.grid);
  const grid = createGrid(
    api.palette,
    spec?.size ?? PART_GRID_SIZE,
    spec?.divisions ?? PART_GRID_DIVISIONS,
  );
  grid.visible = showGrid;
  api.scene.add(grid);
  api.grid = grid;
  api.partGridSpec = spec;
}

function setPartAxesScale(api: SceneApi, factor: number): void {
  api.axes.scale.setScalar(factor);
  api.axes.position.y = 0.012 * factor;
}

/** Existing camera framing for the deterministic placeholder archetype. */
function framePartPlaceholder(
  api: SceneApi,
  preview: PreviewModel,
  requestedDirection?: THREE.Vector3,
): void {
  const { camera, orbit } = api;
  orbit.target.set(0, preview.maxHeight * 0.36, 0);
  const verticalFov = THREE.MathUtils.degToRad(camera.fov);
  const horizontalFov = 2 * Math.atan(Math.tan(verticalFov / 2) * camera.aspect);
  const projectedHalfWidth = Math.max(
    preview.halfWidth * 0.88 + preview.halfDepth * 0.48,
    1.6,
  );
  const projectedHalfHeight = preview.maxHeight * 0.5 + preview.halfDepth * 0.34 + 0.35;
  const distanceForWidth = projectedHalfWidth / Math.tan(horizontalFov / 2);
  const distanceForHeight = projectedHalfHeight / Math.tan(verticalFov / 2);
  const distance = THREE.MathUtils.clamp(
    Math.max(distanceForWidth, distanceForHeight) * 1.16,
    4.8,
    52,
  );
  const viewDirection =
    requestedDirection && requestedDirection.lengthSq() > 1e-10
      ? requestedDirection.clone().normalize()
      : DEFAULT_VIEW_DIRECTION.clone();
  camera.position.copy(orbit.target).addScaledVector(viewDirection, distance);
  camera.near = 0.1;
  camera.far = 600;
  camera.updateProjectionMatrix();
  orbit.minDistance = Math.max(2.2, distance * 0.24);
  orbit.maxDistance = Math.max(16, distance * 2.1);
  orbit.update();
}

/** Fit the part camera to the actual bounds of the loaded real model. */
function framePartReal(
  api: SceneApi,
  object: THREE.Object3D,
  requestedDirection?: THREE.Vector3,
): void {
  const { camera, orbit } = api;
  object.updateMatrixWorld(true);
  const bounds = new THREE.Box3().setFromObject(object);
  if (bounds.isEmpty()) {
    return;
  }
  const sphere = bounds.getBoundingSphere(new THREE.Sphere());
  const target = sphere.center.clone();
  const radius = Math.max(sphere.radius, 0.05);
  const verticalFov = THREE.MathUtils.degToRad(camera.fov);
  const horizontalFov =
    2 * Math.atan(Math.tan(verticalFov / 2) * Math.max(camera.aspect, 0.3));
  const fitFov = Math.min(verticalFov, horizontalFov);
  const distance = THREE.MathUtils.clamp(
    (radius / Math.sin(fitFov / 2)) * 1.22,
    radius * 1.4,
    50000,
  );
  camera.near = Math.max(0.05, distance / 400);
  camera.far = Math.max(600, distance * 40);
  camera.updateProjectionMatrix();
  const viewDirection =
    requestedDirection && requestedDirection.lengthSq() > 1e-10
      ? requestedDirection.clone().normalize()
      : DEFAULT_VIEW_DIRECTION.clone();
  orbit.target.copy(target);
  camera.position.copy(target).addScaledVector(viewDirection, distance);
  orbit.minDistance = Math.max(radius * 0.6, distance * 0.08);
  orbit.maxDistance = Math.max(24, distance * 6);
  orbit.update();
}

/** Reframe a part tab around its real model or placeholder preview. */
function framePartView(api: SceneApi, requestedDirection?: THREE.Vector3): void {
  const direction = requestedDirection ?? currentViewDirection(api);
  if (api.partReal) {
    framePartReal(api, api.partReal.object, direction);
  } else if (api.placeholderGroup && api.placeholderGroup.visible && api.placeholderPreview) {
    framePartPlaceholder(api, api.placeholderPreview, direction);
  }
}

function executeViewCommand(
  api: SceneApi,
  command: ViewCommand,
  selectedInstanceId: string | null,
  hiddenIds: ReadonlySet<string>,
): void {
  if (command.type === "preset") {
    const direction = viewDirectionFor(api.isAssembly, command.preset);
    if (api.isAssembly) {
      frameAssemblyView(api, { direction });
    } else {
      framePartView(api, direction);
    }
    return;
  }
  if (!api.isAssembly) {
    framePartView(api);
    return;
  }
  if (command.type === "focusInstance") {
    const handle = api.instances.get(command.instanceId);
    if (handle && handle.group.visible && handle.meshes.length > 0) {
      frameAssemblyView(api, { onlyInstanceId: command.instanceId });
      return;
    }
  }
  if (
    command.type === "focusSelected" &&
    selectedInstanceId !== null &&
    !hiddenIds.has(selectedInstanceId) &&
    api.instances.get(selectedInstanceId)?.group.visible &&
    (api.instances.get(selectedInstanceId)?.meshes.length ?? 0) > 0
  ) {
    frameAssemblyView(api, { onlyInstanceId: selectedInstanceId });
    return;
  }
  frameAssemblyView(api);
}

/**
 * Part tab: show the real GLB when a geometry view exists (never the
 * placeholder on top of it), otherwise the unchanged placeholder preview.
 * While a geometry exists but its GLB is not cached yet the placeholder is
 * hidden and the React overlay reports loading/error.
 */
function syncPartGeometry(
  api: SceneApi,
  partId: string,
  geometry: PartGeometryView | undefined,
  cache: Map<string, CachedGlb>,
  showGrid: boolean,
): void {
  const placeholder = api.placeholderGroup;
  if (!geometry) {
    const wasReal = api.partReal !== null;
    if (api.partReal) {
      api.root.remove(api.partReal.object);
      disposeRealClone(api.partReal.object);
      api.partReal = null;
    }
    if (placeholder) {
      placeholder.visible = true;
    }
    if (api.partGridSpec !== null) {
      setPartGrid(api, null, showGrid);
    }
    setPartAxesScale(api, 1);
    if (api.partFrameKey !== "placeholder") {
      api.partFrameKey = "placeholder";
      if (wasReal) {
        api.root.rotation.y = 0;
      }
      if (api.placeholderPreview) {
        framePartPlaceholder(api, api.placeholderPreview);
      }
    }
    return;
  }

  // A geometry view exists: the placeholder is never rendered for this part.
  if (placeholder) {
    placeholder.visible = false;
  }
  const cached = lookupCachedGlb(cache, partId, geometry);
  if (!cached) {
    if (api.partReal) {
      api.root.remove(api.partReal.object);
      disposeRealClone(api.partReal.object);
      api.partReal = null;
    }
    api.partFrameKey = null;
    return;
  }
  if (api.partReal?.signature === cached.signature) {
    return;
  }
  if (api.partReal) {
    api.root.remove(api.partReal.object);
    disposeRealClone(api.partReal.object);
    api.partReal = null;
  }
  api.root.rotation.y = 0;
  const object = cloneGlbForRender(cached.scene, `part-real:${partId}`);
  // The part preview is Y-up like glTF; scale metres → millimetres so the
  // model sits on the grid at the workspace's mm scale and frames sensibly.
  object.scale.setScalar(GLB_MM_SCALE);
  api.root.add(object);
  api.root.updateMatrixWorld(true);
  const bounds = new THREE.Box3().setFromObject(object);
  if (bounds.isEmpty()) {
    api.root.remove(object);
    disposeRealClone(object);
    api.partFrameKey = null;
    return;
  }
  api.partReal = { signature: cached.signature, object };
  const size = bounds.getSize(new THREE.Vector3());
  const maxDim = Math.max(size.x, size.y, size.z, 0.001);
  const gridSize = Math.min(20000, Math.max(24, Math.ceil((maxDim * 1.45) / 10) * 10));
  const nextSpec = { size: gridSize, divisions: 24 };
  if (
    !api.partGridSpec ||
    api.partGridSpec.size !== nextSpec.size ||
    api.partGridSpec.divisions !== nextSpec.divisions
  ) {
    setPartGrid(api, nextSpec, showGrid);
  }
  setPartAxesScale(api, THREE.MathUtils.clamp((maxDim * 0.28) / 1.45, 0.3, 80));
  api.partFrameKey = cached.signature;
  framePartReal(api, object);
}

/**
 * Reconcile the Three.js instance groups with the latest Rust snapshot:
 * drop removed instances, (re)build changed or new ones, attach the real GLB
 * when it is cached (placeholder only for parts without geometry), apply
 * stored transforms (except the one being dragged), highlight, and refit the
 * camera when membership or displayed geometry changed.
 */
function syncAssemblyInstances(
  api: SceneApi,
  assembly: Assembly,
  parts: Part[],
  selectedInstanceId: string | null,
  hiddenIds: ReadonlySet<string>,
  geometryByPart: Map<string, PartGeometryView>,
  glbCache: Map<string, CachedGlb>,
): void {
  const partMap = new Map(parts.map((part) => [part.id, part]));
  const liveIds = new Set(assembly.instances.map((instance) => instance.id));
  for (const instanceId of Array.from(api.instances.keys())) {
    if (!liveIds.has(instanceId)) {
      disposeInstanceHandle(api, instanceId);
    }
  }

  const frameKeyParts: string[] = [];
  for (const instance of assembly.instances) {
    const part = partMap.get(instance.partId);
    const partName = part?.name ?? null;
    let handle = api.instances.get(instance.id);
    if (handle && (handle.partId !== instance.partId || handle.partName !== partName)) {
      disposeInstanceHandle(api, instance.id);
      handle = undefined;
    }
    const geometry = geometryByPart.get(instance.partId);
    const cached = geometry ? lookupCachedGlb(glbCache, instance.partId, geometry) : null;
    if (!handle) {
      handle = createInstanceHandle(api, instance, part, geometryByPart, glbCache);
    } else {
      refreshInstanceContent(api, handle, part, geometry, cached);
    }
    if (instance.id !== api.draggingInstanceId) {
      applyInstanceTransform(handle.group, instance.transform);
    }
    handle.group.visible = !hiddenIds.has(instance.id);
    frameKeyParts.push(
      `${instance.id}:${instance.partId}:${partName ?? ""}:${handle.appearanceKey}`,
    );
  }

  updateSelectionVisuals(api, selectedInstanceId, hiddenIds);

  const frameKey = frameKeyParts.join("\u0001");
  if (api.frameKey !== frameKey) {
    api.frameKey = frameKey;
    frameAssemblyView(api);
  }
}

/** Attach the gizmo only for a movable (fixed or unconstrained) selected instance. */
function updateGizmoAttachment(
  api: SceneApi,
  assembly: Assembly | null,
  selectedInstanceId: string | null,
  movable: boolean,
  busy: boolean,
  mode: GizmoMode,
  picking: boolean,
): void {
  const transform = api.transform;
  const handle =
    assembly !== null && selectedInstanceId !== null
      ? api.instances.get(selectedInstanceId)
      : undefined;
  // Picking suppresses the gizmo so its handles cannot steal anchor clicks.
  if (assembly === null || !handle || !handle.group.visible || !movable || busy || picking) {
    transform.enabled = false;
    if (transform.object) {
      transform.detach();
    }
    return;
  }
  transform.setMode(mode === "rotate" ? "rotate" : "translate");
  if (transform.object !== handle.group) {
    transform.attach(handle.group);
  }
  transform.enabled = true;
}

// ----------------------------------------------------------- anchor markers

function clearAnchorMarkers(api: SceneApi): void {
  disposeObject(api.anchorMarkers);
  api.anchorMarkers.clear();
  api.anchorMarkerMeshes = [];
}

/**
 * Show one clickable marker per anchor of the required kind at its world
 * position (mirroring the solver's anchor convention):
 *  - face anchors: a flat disc facing along the anchor normal, with a short
 *    outward stem so it reads as a face even when viewed edge-on;
 *  - axis anchors: a conical arrow along the axis direction with a small
 *    centred collar.
 * The chosen A anchor is highlighted in a distinct mint accent.
 */
function syncAnchorMarkers(
  api: SceneApi,
  assembly: Assembly | null,
  parts: Part[],
  kind: ConstraintKind | null,
  selectedA: PickedAnchor | null,
  hiddenIds: ReadonlySet<string>,
): void {
  clearAnchorMarkers(api);
  if (!assembly || !kind) {
    return;
  }
  const partsById = new Map(parts.map((part) => [part.id, part]));
  const groups = new Map<string, THREE.Object3D>();
  for (const [instanceId, handle] of api.instances) {
    if (!hiddenIds.has(instanceId) && handle.group.visible) {
      groups.set(instanceId, handle.group);
    }
  }
  const anchors = resolvePickAnchors(assembly, partsById, kind, groups);
  const up = new THREE.Vector3(0, 0, 1);
  const quat = new THREE.Quaternion();
  const markerGeometry = new THREE.SphereGeometry(ANCHOR_MARKER_RADIUS, 12, 10);
  const faceGeometry = new THREE.CircleGeometry(ANCHOR_MARKER_RADIUS * 1.45, 24);
  const stemGeometry = new THREE.CylinderGeometry(
    ANCHOR_MARKER_RADIUS * 0.16,
    ANCHOR_MARKER_RADIUS * 0.16,
    ANCHOR_MARKER_RADIUS * 1.6,
    10,
  );
  const axisConeGeometry = new THREE.ConeGeometry(
    ANCHOR_MARKER_RADIUS * 0.65,
    ANCHOR_MARKER_RADIUS * 2.1,
    14,
  );
  const axisShaftGeometry = new THREE.CylinderGeometry(
    ANCHOR_MARKER_RADIUS * 0.14,
    ANCHOR_MARKER_RADIUS * 0.14,
    ANCHOR_MARKER_RADIUS * 2.3,
    10,
  );

  for (const entry of anchors) {
    const selected =
      selectedA !== null &&
      selectedA.instanceId === entry.instanceId &&
      selectedA.anchorId === entry.anchor.id;
    const color = selected ? ANCHOR_SELECTED_COLOR : ANCHOR_MARKER_COLOR;
    const tint = new THREE.Color(color);
    const faceMaterial = new THREE.MeshBasicMaterial({
      color: tint,
      side: THREE.DoubleSide,
      transparent: true,
      opacity: selected ? 0.92 : 0.72,
      depthTest: false,
      depthWrite: false,
    });
    const solidMaterial = new THREE.MeshBasicMaterial({
      color: tint,
      transparent: true,
      opacity: selected ? 0.98 : 0.8,
      depthTest: false,
      depthWrite: false,
    });

    const marker = new THREE.Group();
    marker.position.copy(entry.worldPosition);
    quat.setFromUnitVectors(up, entry.worldDirection);
    marker.quaternion.copy(quat);
    marker.renderOrder = 5;

    // Invisible but raycastable sphere makes clicking a marker reliable.
    const hitSphere = new THREE.Mesh(
      markerGeometry,
      new THREE.MeshBasicMaterial({ visible: false }),
    );
    hitSphere.userData.instanceId = entry.instanceId;
    hitSphere.userData.anchorId = entry.anchor.id;
    hitSphere.renderOrder = -1;
    marker.add(hitSphere);
    api.anchorMarkerMeshes.push(hitSphere);

    if (kind === "faceCoincident") {
      const disc = new THREE.Mesh(faceGeometry, faceMaterial);
      disc.position.z = ANCHOR_MARKER_RADIUS * 0.08;
      marker.add(disc);
      const stem = new THREE.Mesh(stemGeometry, solidMaterial);
      stem.rotation.x = Math.PI / 2;
      stem.position.z = ANCHOR_MARKER_RADIUS * 0.8;
      marker.add(stem);
      const tip = new THREE.Mesh(axisConeGeometry, solidMaterial);
      tip.rotation.x = Math.PI / 2;
      tip.position.z = ANCHOR_MARKER_RADIUS * 2.2;
      marker.add(tip);
    } else {
      const collar = new THREE.Mesh(faceGeometry, faceMaterial);
      collar.position.z = ANCHOR_MARKER_RADIUS * 0.08;
      marker.add(collar);
      const shaft = new THREE.Mesh(axisShaftGeometry, solidMaterial);
      shaft.rotation.x = Math.PI / 2;
      shaft.position.z = ANCHOR_MARKER_RADIUS * 1.15;
      marker.add(shaft);
      const arrow = new THREE.Mesh(axisConeGeometry, solidMaterial);
      arrow.rotation.x = Math.PI / 2;
      arrow.position.z = ANCHOR_MARKER_RADIUS * 2.35;
      marker.add(arrow);
    }

    api.anchorMarkers.add(marker);
  }
}

// ------------------------------------------------------------------- component

export default function Viewport({
  item,
  assembly,
  parts,
  geometries,
  selectedInstanceId,
  hiddenInstanceIds,
  busy,
  viewportControllerRef,
  constraintPick,
  onPickAnchor,
  onCancelConstraintPick,
  onSelectInstance,
  onHiddenInstanceIdsChange,
  onCommitTransform,
  settings,
  tone,
}: ViewportProps) {
  const hostRef = useRef<HTMLDivElement>(null);
  const [webglError, setWebglError] = useState<string | null>(null);
  const [gizmoError, setGizmoError] = useState<string | null>(null);
  const [gizmoMode, setGizmoMode] = useState<GizmoMode>("translate");
  const [sceneMenu, setSceneMenu] = useState<SceneMenuState | null>(null);

  const apiRef = useRef<SceneApi | null>(null);

  const isAssembly = item.kind === "assembly";
  const activeAssembly = isAssembly ? assembly : null;
  const hiddenSet = useMemo(() => new Set(hiddenInstanceIds), [hiddenInstanceIds]);
  const visibleInstanceCount =
    activeAssembly === null
      ? 0
      : activeAssembly.instances.filter((instance) => !hiddenSet.has(instance.id)).length;
  const hiddenInstanceCount =
    activeAssembly === null ? 0 : activeAssembly.instances.length - visibleInstanceCount;
  const picking = isAssembly && constraintPick !== null;
  const selectedInstance =
    activeAssembly?.instances.find((instance) => instance.id === selectedInstanceId) ??
    null;
  const selectedVisible =
    selectedInstance !== null && !hiddenSet.has(selectedInstance.id);
  const selectedDriven =
    activeAssembly !== null &&
    selectedInstance !== null &&
    selectedVisible &&
    isInstanceDriven(activeAssembly, selectedInstance);
  const selectedMovable = selectedInstance !== null && selectedVisible && !selectedDriven;

  const hideInstance = (instanceId: string) => {
    if (!hiddenSet.has(instanceId)) {
      onHiddenInstanceIdsChange([
        ...hiddenInstanceIds.filter((entry) => entry !== instanceId),
        instanceId,
      ]);
    }
  };

  const showInstance = (instanceId: string) => {
    onHiddenInstanceIdsChange(
      hiddenInstanceIds.filter((entry) => entry !== instanceId),
    );
  };

  const showAllInstances = () => {
    onHiddenInstanceIdsChange([]);
  };

  const isolateInstance = (instanceId: string) => {
    if (activeAssembly !== null) {
      onHiddenInstanceIdsChange(
        activeAssembly.instances
          .filter((instance) => instance.id !== instanceId)
          .map((instance) => instance.id),
      );
    }
    viewportControllerRef.current?.execute({
      type: "focusInstance",
      instanceId,
    });
  };

  // Latest React values for the long-lived Three.js handlers / loop.
  const viewRef = useRef({
    assembly,
    parts,
    selectedInstanceId,
    hiddenInstanceIds,
    selectedMovable,
    busy,
    constraintPick,
    onPickAnchor,
    onCancelConstraintPick,
    onSelectInstance,
    onCommitTransform,
  });
  viewRef.current = {
    assembly,
    parts,
    selectedInstanceId,
    hiddenInstanceIds,
    selectedMovable,
    busy,
    constraintPick,
    onPickAnchor,
    onCancelConstraintPick,
    onSelectInstance,
    onCommitTransform,
  };

  const settingsRef = useRef(settings);
  settingsRef.current = settings;
  const toneRef = useRef<Tone>(tone);
  toneRef.current = tone;
  const autoRotateRef = useRef(settings.autoRotate);
  const reducedMotionRef = useRef(
    typeof window !== "undefined" && typeof window.matchMedia === "function"
      ? window.matchMedia("(prefers-reduced-motion: reduce)").matches
      : false,
  );
  const [reducedMotion, setReducedMotion] = useState(reducedMotionRef.current);
  const gizmoModeRef = useRef<GizmoMode>(gizmoMode);
  gizmoModeRef.current = gizmoMode;

  const sceneRef = useRef<THREE.Scene | null>(null);
  const rendererRef = useRef<THREE.WebGLRenderer | null>(null);

  // ------------------------------------------------------ real geometry state
  const geometryList = geometries ?? NO_GEOMETRIES;
  const geometryByPart = useMemo(() => {
    const map = new Map<string, PartGeometryView>();
    for (const geometry of geometryList) {
      if (geometry && typeof geometry.partId === "string") {
        map.set(geometry.partId, geometry);
      }
    }
    return map;
  }, [geometryList]);
  const geometryByPartRef = useRef(geometryByPart);
  geometryByPartRef.current = geometryByPart;

  /** Per-viewport GLB cache: loaded once per part, disposed on release/unmount. */
  const glbCacheRef = useRef<Map<string, CachedGlb>>(new Map());
  const glbPendingRef = useRef<Map<string, PendingGlb>>(new Map());
  const [glbStates, setGlbStates] = useState<Record<string, GlbState>>({});

  // Parts whose geometry the shown target needs (part tab: itself; assembly:
  // every instance's part with a geometry view), deduplicated per part.
  const neededGeometries = useMemo(() => {
    const result: Array<{ partId: string; geometry: PartGeometryView; signature: string }> = [];
    const seen = new Set<string>();
    const add = (partId: string) => {
      if (seen.has(partId)) {
        return;
      }
      const geometry = geometryByPart.get(partId);
      if (!geometry) {
        return;
      }
      seen.add(partId);
      result.push({ partId, geometry, signature: geometrySignature(geometry) });
    };
    if (item.kind === "part") {
      add(item.id);
    } else if (assembly) {
      for (const instance of assembly.instances) {
        add(instance.partId);
      }
    }
    result.sort((left, right) => (left.partId < right.partId ? -1 : left.partId > right.partId ? 1 : 0));
    return result;
  }, [item.kind, item.id, assembly, geometryByPart]);

  // 1. Build the scene + controls for the selected file (and only that file).
  //    Every resource created here is released in the cleanup below.
  useEffect(() => {
    const host = hostRef.current;
    if (!host) {
      return;
    }

    let renderer: THREE.WebGLRenderer;
    try {
      renderer = new THREE.WebGLRenderer({
        antialias: true,
        alpha: false,
        powerPreference: "high-performance",
      });
    } catch {
      setWebglError("当前环境无法创建 WebGL 上下文，三维占位预览暂不可用。");
      return;
    }
    setWebglError(null);
    setGizmoError(null);

    const palette = TONES[toneRef.current];
    renderer.setPixelRatio(Math.min(window.devicePixelRatio || 1, 2));
    renderer.outputColorSpace = THREE.SRGBColorSpace;
    renderer.toneMapping = THREE.ACESFilmicToneMapping;
    renderer.toneMappingExposure = 1.08;
    renderer.domElement.className = "viewport-canvas";
    renderer.domElement.setAttribute("aria-hidden", "true");
    host.replaceChildren(renderer.domElement);
    rendererRef.current = renderer;

    const scene = new THREE.Scene();
    scene.background = new THREE.Color(palette.background);
    sceneRef.current = scene;

    const camera = new THREE.PerspectiveCamera(35, 1, 0.1, 600);
    // Rust assembly coordinates are Z-up (anchor "top" faces +Z, offsets run
    // along Z); the part-tab preview keeps the original Y-up presentation.
    const isAssemblyScene = item.kind === "assembly";
    if (isAssemblyScene) {
      camera.up.set(0, 0, 1);
    }

    const hemisphere = new THREE.HemisphereLight(
      palette.hemiSky,
      palette.hemiGround,
      palette.hemiIntensity,
    );
    scene.add(hemisphere);

    const keyLight = new THREE.DirectionalLight(palette.keyColor, palette.keyIntensity);
    keyLight.position.set(6, 9, 5);
    scene.add(keyLight);

    const rimLight = new THREE.DirectionalLight(palette.rimColor, palette.rimIntensity);
    rimLight.position.set(-6, 4.5, -5);
    scene.add(rimLight);

    // A soft fill from below keeps undersides readable after the orbit is
    // allowed below the ground plane (Z-up for assemblies, Y-up for parts).
    const fillLight = new THREE.DirectionalLight(
      palette.keyColor,
      palette.keyIntensity * 0.55,
    );
    fillLight.position.set(
      2,
      isAssemblyScene ? -5 : -6,
      isAssemblyScene ? -6 : 3,
    );
    scene.add(fillLight);

    const root = new THREE.Group();
    scene.add(root);

    const grid = createGrid(
      palette,
      isAssemblyScene ? ASSEMBLY_GRID_SIZE : PART_GRID_SIZE,
      isAssemblyScene ? ASSEMBLY_GRID_DIVISIONS : PART_GRID_DIVISIONS,
    );
    if (isAssemblyScene) {
      // GridHelper lies in XZ; lay it on the XY ground plane for Z-up.
      grid.rotation.x = Math.PI / 2;
    }
    grid.visible = settingsRef.current.showGrid;
    scene.add(grid);

    const axes = new THREE.AxesHelper(isAssemblyScene ? ASSEMBLY_AXES_SIZE : 1.45);
    const axesMaterial = axes.material as THREE.LineBasicMaterial;
    axesMaterial.transparent = true;
    axesMaterial.opacity = 0.85;
    axesMaterial.depthWrite = false;
    if (isAssemblyScene) {
      axes.position.z = 0.05;
    } else {
      axes.position.y = 0.012;
    }
    axes.visible = settingsRef.current.showAxes;
    scene.add(axes);

    const controls = new OrbitControls(camera, renderer.domElement);
    controls.enableDamping = true;
    controls.dampingFactor = 0.08;
    controls.enablePan = true;
    controls.zoomToCursor = true;
    controls.rotateSpeed = 0.72;
    controls.zoomSpeed = 0.8;
    controls.minPolarAngle = 0.02;
    controls.maxPolarAngle = Math.PI - 0.02;
    controls.mouseButtons = {
      LEFT: THREE.MOUSE.ROTATE,
      MIDDLE: THREE.MOUSE.DOLLY,
      RIGHT: THREE.MOUSE.PAN,
    };
    controls.autoRotateSpeed = 0.65;

    controls.autoRotate =
      isAssemblyScene && settingsRef.current.autoRotate && !reducedMotionRef.current;

    const transform = new TransformControls(camera, renderer.domElement);
    transform.setSpace("world");
    transform.setMode(gizmoModeRef.current === "rotate" ? "rotate" : "translate");
    transform.setSize(0.82);
    transform.enabled = false;
    const transformHelper = transform.getHelper();
    scene.add(transformHelper);

    const api: SceneApi = {
      scene,
      camera,
      renderer,
      orbit: controls,
      transform,
      root,
      instances: new Map(),
      selectionBox: null,
      palette,
      isAssembly: isAssemblyScene,
      draggingInstanceId: null,
      frameKey: null,
      grid,
      axes,
      hemisphere,
      keyLight,
      rimLight,
      fillLight,
      placeholderGroup: null,
      placeholderPreview: null,
      partReal: null,
      partFrameKey: null,
      partGridSpec: null,
      anchorMarkers: new THREE.Group(),
      anchorMarkerMeshes: [],
    };
    api.anchorMarkers.name = "assembly-anchor-markers";
    scene.add(api.anchorMarkers);
    apiRef.current = api;

    // ----- gizmo drag lifecycle: one command per completed drag, none during it
    const drag = { dirty: false };

    const finishGizmoDrag = () => {
      const instanceId = api.draggingInstanceId;
      if (!drag.dirty || instanceId === null) {
        return;
      }
      drag.dirty = false;
      const state = viewRef.current;
      const currentAssembly = state.assembly;
      const handle = api.instances.get(instanceId);
      if (currentAssembly === null || !handle) {
        return;
      }
      const { x, y, z } = handle.group.position;
      const { x: qx, y: qy, z: qz, w: qw } = handle.group.quaternion;
      const translation: [number, number, number] = [x, y, z];
      const rotation: [number, number, number, number] = [qx, qy, qz, qw];
      void state
        .onCommitTransform(currentAssembly.id, instanceId, translation, rotation)
        .then((error) => {
          if (apiRef.current !== api) {
            return;
          }
          if (error === null) {
            setGizmoError(null);
            return;
          }
          // Rust rejected the command: put the placeholder back on the last
          // stored transform and explain why nothing was saved.
          const stored = viewRef.current.assembly?.instances.find(
            (instance) => instance.id === instanceId,
          );
          const restored = api.instances.get(instanceId);
          if (stored && restored) {
            applyInstanceTransform(restored.group, stored.transform);
            api.selectionBox?.update();
          }
          setGizmoError(error);
        });
    };

    const handleDraggingChanged = (event: { value: unknown }) => {
      const dragging = Boolean(event.value);
      controls.enabled = !dragging;
      // Auto-rotation would make anchor markers drift under the pointer.
      controls.autoRotate =
        api.isAssembly &&
        !dragging &&
        viewRef.current.constraintPick === null &&
        settingsRef.current.autoRotate &&
        !reducedMotionRef.current;
      if (dragging) {
        const state = viewRef.current;
        api.draggingInstanceId =
          state.selectedInstanceId !== null &&
          state.selectedMovable &&
          !state.busy
            ? state.selectedInstanceId
            : null;
        if (api.draggingInstanceId !== null) {
          setGizmoError(null);
        }
        return;
      }
      // `mouseUp` normally commits first; this is a fallback if the pointer
      // left the window before the gizmo dispatched it.
      finishGizmoDrag();
      api.draggingInstanceId = null;
    };

    const handleObjectChange = () => {
      if (api.draggingInstanceId === null) {
        return;
      }
      drag.dirty = true;
      api.selectionBox?.update();
    };

    const handleMouseUp = () => {
      finishGizmoDrag();
    };

    transform.addEventListener("dragging-changed", handleDraggingChanged);
    transform.addEventListener("objectChange", handleObjectChange);
    transform.addEventListener("mouseUp", handleMouseUp);

    // ----- viewport click selection (raycast against real/placeholder meshes
    //       and anchor markers while a constraint pick is active)
    const raycaster = new THREE.Raycaster();
    const pointer = new THREE.Vector2();
    let downX = 0;
    let downY = 0;
    let downActive = false;
    let downOnGizmo = false;
    // A right-button drag pans the camera; only a right-button click with no
    // meaningful travel opens the context menu on the following contextmenu.
    let rightDownX: number | null = null;
    let rightDownY: number | null = null;

    const canvas = renderer.domElement;

    const handlePointerDown = (event: PointerEvent) => {
      if (event.button !== 0) {
        if (event.button === 2) {
          rightDownX = event.clientX;
          rightDownY = event.clientY;
        } else {
          rightDownX = null;
          rightDownY = null;
        }
        return;
      }
      rightDownX = null;
      rightDownY = null;
      // TransformControls' own pointerdown listener is registered earlier and
      // has already refreshed `axis`; a non-null axis means a gizmo handle.
      downActive = true;
      downOnGizmo = transform.axis !== null || transform.dragging;
      downX = event.clientX;
      downY = event.clientY;
    };

    const handlePointerUp = (event: PointerEvent) => {
      if (event.button !== 0 || !downActive) {
        downActive = false;
        return;
      }
      downActive = false;
      if (downOnGizmo || transform.dragging) {
        return;
      }
      if (Math.hypot(event.clientX - downX, event.clientY - downY) > 4) {
        return;
      }
      const rect = canvas.getBoundingClientRect();
      if (rect.width === 0 || rect.height === 0) {
        return;
      }
      pointer.x = ((event.clientX - rect.left) / rect.width) * 2 - 1;
      pointer.y = -((event.clientY - rect.top) / rect.height) * 2 + 1;
      raycaster.setFromCamera(pointer, camera);
      const state = viewRef.current;
      const pickable: THREE.Object3D[] = [];
      for (const handle of api.instances.values()) {
        if (handle.group.visible) {
          pickable.push(...handle.meshes);
        }
      }
      const pick = state.constraintPick;
      if (pick && state.assembly) {
        const meshHits = raycaster.intersectObjects(pickable, false) as THREE.Intersection<
          THREE.Object3D
        >[];
        const partsById = new Map(state.parts.map((part) => [part.id, part]));
        const groups = new Map<string, THREE.Object3D>();
        for (const [instanceId, handle] of api.instances) {
          if (handle.group.visible) {
            groups.set(instanceId, handle.group);
          }
        }
        const anchors = resolvePickAnchors(state.assembly, partsById, pick.kind, groups);
        let chosen: PickedAnchor | null = null;
        // Prefer an exact marker hit when one is under the pointer.
        const markerHits = raycaster.intersectObjects(api.anchorMarkerMeshes, false);
        for (const hit of markerHits) {
          const instanceId = hit.object.userData.instanceId;
          const anchorId = hit.object.userData.anchorId;
          if (
            typeof instanceId === "string" &&
            typeof anchorId === "string" &&
            api.instances.has(instanceId) &&
            anchors.some((a) => a.instanceId === instanceId && a.anchor.id === anchorId)
          ) {
            chosen = { instanceId, anchorId };
            break;
          }
        }
        if (!chosen) {
          chosen = pickAnchorForClick({
            anchors,
            camera,
            rect,
            clientX: event.clientX,
            clientY: event.clientY,
            raycaster,
            meshHits,
          });
        }
        if (!chosen) {
          return;
        }
        const a = pick.a ?? null;
        if (a && a.instanceId === chosen.instanceId && a.anchorId === chosen.anchorId) {
          return;
        }
        state.onPickAnchor(chosen);
        return;
      }
      if (pickable.length === 0) {
        viewRef.current.onSelectInstance(null);
        return;
      }
      const hits = raycaster.intersectObjects(pickable, false);
      if (hits.length === 0) {
        viewRef.current.onSelectInstance(null);
        return;
      }
      const hitId = hits[0].object.userData.instanceId;
      if (typeof hitId === "string" && api.instances.has(hitId)) {
        viewRef.current.onSelectInstance(hitId);
      }
    };

    const handleContextMenu = (event: MouseEvent) => {
      event.preventDefault();
      const rightDragDistance =
        rightDownX === null || rightDownY === null
          ? 0
          : Math.hypot(event.clientX - rightDownX, event.clientY - rightDownY);
      rightDownX = null;
      rightDownY = null;
      if (rightDragDistance > 4) {
        return;
      }
      const state = viewRef.current;
      if (state.constraintPick !== null) {
        return;
      }
      let hitId: string | null = null;
      const rect = canvas.getBoundingClientRect();
      if (rect.width > 0 && rect.height > 0) {
        pointer.x = ((event.clientX - rect.left) / rect.width) * 2 - 1;
        pointer.y = -((event.clientY - rect.top) / rect.height) * 2 + 1;
        raycaster.setFromCamera(pointer, camera);
        const pickable: THREE.Object3D[] = [];
        for (const handle of api.instances.values()) {
          if (handle.group.visible) {
            pickable.push(...handle.meshes);
          }
        }
        const hits = raycaster.intersectObjects(pickable, false);
        if (hits.length > 0) {
          const candidate = hits[0].object.userData.instanceId;
          if (typeof candidate === "string" && api.instances.has(candidate)) {
            hitId = candidate;
          }
        }
      }
      if (hitId !== null) {
        state.onSelectInstance(hitId);
      }
      setSceneMenu({ x: event.clientX, y: event.clientY, instanceId: hitId });
    };

    canvas.addEventListener("pointerdown", handlePointerDown);
    canvas.addEventListener("pointerup", handlePointerUp);
    canvas.addEventListener("contextmenu", handleContextMenu);
    const handleKeyDown = (event: KeyboardEvent) => {
      if (event.key === "Escape" && viewRef.current.constraintPick !== null) {
        event.preventDefault();
        viewRef.current.onCancelConstraintPick();
      }
    };
    window.addEventListener("keydown", handleKeyDown);

    const resize = () => {
      const width = host.clientWidth;
      const height = host.clientHeight;
      if (width === 0 || height === 0) {
        return;
      }
      renderer.setPixelRatio(Math.min(window.devicePixelRatio || 1, 2));
      renderer.setSize(width, height, false);
      camera.aspect = width / height;
      camera.updateProjectionMatrix();
    };
    resize();

    if (!isAssemblyScene) {
      // Build the deterministic placeholder preview now; it is only visible
      // when the part has no Sculta geometry view.
      const edgeMaterial = new THREE.LineBasicMaterial({
        color: palette.edgeColor,
        transparent: true,
        opacity: palette.edgeOpacity,
        depthWrite: false,
      });
      const preview = buildPartPreview(item.name, edgeMaterial);
      root.add(preview.model);
      api.placeholderGroup = preview.model;
      api.placeholderPreview = preview;
      syncPartGeometry(
        api,
        item.id,
        geometryByPartRef.current.get(item.id),
        glbCacheRef.current,
        settingsRef.current.showGrid,
      );
    } else {
      const current = viewRef.current;
      if (current.assembly) {
        syncAssemblyInstances(
          api,
          current.assembly,
          current.parts,
          current.selectedInstanceId,
          new Set(current.hiddenInstanceIds),
          geometryByPartRef.current,
          glbCacheRef.current,
        );
      } else {
        frameAssemblyView(api);
      }
    }

    const resizeObserver = new ResizeObserver(resize);
    resizeObserver.observe(host);

    let lastTime: number | null = null;
    const handleContextLost = (event: Event) => {
      event.preventDefault();
      setWebglError("WebGL 上下文已丢失，三维预览暂时不可用，请重新打开标签页重试。");
    };
    canvas.addEventListener("webglcontextlost", handleContextLost, false);

    renderer.setAnimationLoop((time) => {
      if (!api.isAssembly && lastTime !== null && autoRotateRef.current && !reducedMotionRef.current) {
        const delta = Math.min(time - lastTime, 80);
        root.rotation.y = (root.rotation.y + delta * 0.00022) % (Math.PI * 2);
      }
      lastTime = time;
      controls.update();
      // A ground grid seen from below would draw across the underside of the
      // model. Keep the view clean by only showing it from the upper half-space.
      const gridAboveGround = api.isAssembly
        ? camera.position.z >= 0
        : camera.position.y >= 0;
      api.grid.visible = settingsRef.current.showGrid && gridAboveGround;
      renderer.render(scene, camera);
    });

    return () => {
      renderer.setAnimationLoop(null);
      resizeObserver.disconnect();
      canvas.removeEventListener("webglcontextlost", handleContextLost, false);
      canvas.removeEventListener("pointerdown", handlePointerDown);
      canvas.removeEventListener("pointerup", handlePointerUp);
      canvas.removeEventListener("contextmenu", handleContextMenu);
      window.removeEventListener("keydown", handleKeyDown);
      transform.removeEventListener("dragging-changed", handleDraggingChanged);
      transform.removeEventListener("objectChange", handleObjectChange);
      transform.removeEventListener("mouseUp", handleMouseUp);
      transform.enabled = false;
      transform.detach();
      controls.dispose();
      transform.dispose();
      // Release what this scene owns. Per-handle real GLB clones only have
      // unique materials; their geometries/textures belong to the GLB cache
      // (released below or by the unmount cleanup), so detach them first.
      for (const handle of api.instances.values()) {
        clearInstanceContent(handle);
      }
      api.instances.clear();
      if (api.partReal) {
        api.root.remove(api.partReal.object);
        disposeRealClone(api.partReal.object);
        api.partReal = null;
      }
      scene.remove(transformHelper);
      clearAnchorMarkers(api);
      scene.remove(api.anchorMarkers);
      disposeObject(scene);
      renderer.dispose();
      renderer.forceContextLoss();
      canvas.remove();
      api.selectionBox = null;
      if (apiRef.current === api) {
        apiRef.current = null;
      }
      sceneRef.current = null;
      rendererRef.current = null;
    };
    // The scene is rebuilt only when the shown file changes. Assembly
    // instances, selection and settings are synced in place by later effects.
    // eslint-disable-next-line react-hooks/exhaustive-deps
  }, [item.kind, item.id, item.name]);

  // 1b. Publish the imperative camera controller for ribbon buttons, global
  //     shortcuts and context menus. The controller dies with this viewport.
  useEffect(() => {
    const controller: ViewportController = {
      execute(command) {
        const api = apiRef.current;
        if (!api) {
          return;
        }
        executeViewCommand(
          api,
          command,
          viewRef.current.selectedInstanceId,
          new Set(viewRef.current.hiddenInstanceIds),
        );
      },
    };
    viewportControllerRef.current = controller;
    return () => {
      if (viewportControllerRef.current === controller) {
        viewportControllerRef.current = null;
      }
    };
  }, [viewportControllerRef]);

  // 2. Read/cache the GLBs needed by the shown target. One request per part;
  //    stale responses (part changed, geometry replaced, unmount) are ignored
  //    and their parsed scenes disposed.
  useEffect(() => {
    const cache = glbCacheRef.current;
    const pending = glbPendingRef.current;
    const needed = new Map<string, string>();
    for (const entry of neededGeometries) {
      needed.set(entry.partId, entry.signature);
    }

    // Release cache entries that are no longer needed or whose view changed.
    for (const [partId, entry] of Array.from(cache.entries())) {
      if (needed.get(partId) !== entry.signature) {
        cache.delete(partId);
        disposeObject(entry.scene, true);
      }
    }
    // Cancel in-flight requests that are stale for the same reasons.
    for (const [partId, entry] of Array.from(pending.entries())) {
      if (needed.get(partId) !== entry.signature) {
        entry.cancelled = true;
        pending.delete(partId);
      }
    }
    // Drop UI state that no longer matches any needed geometry.
    setGlbStates((previous) => {
      let changed = false;
      const next: Record<string, GlbState> = {};
      for (const [partId, state] of Object.entries(previous)) {
        const signature = needed.get(partId);
        if (signature !== undefined && state.signature === signature) {
          next[partId] = state;
        } else {
          changed = true;
        }
      }
      return changed ? next : previous;
    });

    for (const [partId, signature] of needed) {
      if (cache.has(partId) || pending.has(partId)) {
        continue;
      }
      const ticket: PendingGlb = { signature, cancelled: false };
      pending.set(partId, ticket);
      setGlbStates((previous) => {
        const current = previous[partId];
        if (current && current.signature === signature && current.status === "loading") {
          return previous;
        }
        return { ...previous, [partId]: { status: "loading", signature } };
      });
      void (async () => {
        try {
          const raw = await readPartGlb(partId);
          const buffer = glbBytesToArrayBuffer(raw);
          const scene = await parseGlbBuffer(buffer);
          if (ticket.cancelled || pending.get(partId) !== ticket) {
            disposeObject(scene, true);
            return;
          }
          if (new THREE.Box3().setFromObject(scene).isEmpty()) {
            disposeObject(scene, true);
            throw new Error("GLB 中没有可显示的网格几何。");
          }
          pending.delete(partId);
          styleUnstyledScultaMaterials(scene);
          cache.set(partId, { signature, scene });
          setGlbStates((previous) => {
            if (ticket.cancelled) {
              return previous;
            }
            return { ...previous, [partId]: { status: "loaded", signature } };
          });
        } catch (error) {
          if (ticket.cancelled || pending.get(partId) !== ticket) {
            return;
          }
          pending.delete(partId);
          const message =
            error instanceof Error && error.message.trim() !== ""
              ? error.message
              : describeBackendError(error);
          setGlbStates((previous) => ({
            ...previous,
            [partId]: { status: "error", signature, message },
          }));
        }
      })();
    }
    // `neededGeometries` is memoized from item kind/id, assembly and geometries.
  }, [neededGeometries]);

  // Release every cached real scene (geometries, materials, textures) and
  // cancel in-flight loads when the viewport unmounts.
  useEffect(() => {
    const cache = glbCacheRef.current;
    const pending = glbPendingRef.current;
    return () => {
      for (const entry of pending.values()) {
        entry.cancelled = true;
      }
      pending.clear();
      for (const entry of cache.values()) {
        disposeObject(entry.scene, true);
      }
      cache.clear();
    };
  }, []);

  // 3. Reconcile the live scene with the snapshot, geometry views and cache.
  useEffect(() => {
    const api = apiRef.current;
    if (!api) {
      return;
    }
    if (isAssembly) {
      if (assembly) {
        syncAssemblyInstances(
          api,
          assembly,
          parts,
          selectedInstanceId,
          hiddenSet,
          geometryByPart,
          glbCacheRef.current,
        );
      }
    } else {
      syncPartGeometry(
        api,
        item.id,
        geometryByPart.get(item.id),
        glbCacheRef.current,
        settingsRef.current.showGrid,
      );
    }
    // `glbStates` changes when a load settles, which is what attaches the
    // freshly cached GLB; geometryByPart changes when snapshots add/remove one.
    // eslint-disable-next-line react-hooks/exhaustive-deps
  }, [item.kind, item.id, item.name, assembly, parts, hiddenSet, geometryByPart, glbStates]);

  // 4. Display toggles update the existing scene without rebuilding it.
  useEffect(() => {
    const api = apiRef.current;
    if (api) {
      api.grid.visible = settings.showGrid;
    }
  }, [settings.showGrid]);

  useEffect(() => {
    const api = apiRef.current;
    if (api) {
      api.axes.visible = settings.showAxes;
    }
  }, [settings.showAxes]);

  useEffect(() => {
    autoRotateRef.current = settings.autoRotate;
    const api = apiRef.current;
    if (api) {
      api.orbit.autoRotate =
        api.isAssembly &&
        settings.autoRotate &&
        constraintPick === null &&
        !reducedMotionRef.current &&
        api.draggingInstanceId === null;
    }
  }, [settings.autoRotate, reducedMotion, constraintPick]);

  // 5. Theme changes recolor the live scene; geometry and camera stay put.
  useEffect(() => {
    const api = apiRef.current;
    if (!api) {
      return;
    }
    const palette = TONES[tone];
    api.palette = palette;
    api.scene.background = new THREE.Color(palette.background);
    api.hemisphere.color.set(palette.hemiSky);
    api.hemisphere.groundColor.set(palette.hemiGround);
    api.hemisphere.intensity = palette.hemiIntensity;
    api.keyLight.color.set(palette.keyColor);
    api.keyLight.intensity = palette.keyIntensity;
    api.rimLight.color.set(palette.rimColor);
    api.rimLight.intensity = palette.rimIntensity;
    api.fillLight.color.set(palette.keyColor);
    api.fillLight.intensity = palette.keyIntensity * 0.55;

    api.scene.remove(api.grid);
    disposeObject(api.grid);
    const nextGrid = api.isAssembly
      ? createGrid(palette, ASSEMBLY_GRID_SIZE, ASSEMBLY_GRID_DIVISIONS)
      : createGrid(
          palette,
          api.partGridSpec?.size ?? PART_GRID_SIZE,
          api.partGridSpec?.divisions ?? PART_GRID_DIVISIONS,
        );
    if (api.isAssembly) {
      nextGrid.rotation.x = Math.PI / 2;
    }
    nextGrid.visible = settingsRef.current.showGrid;
    api.scene.add(nextGrid);
    api.grid = nextGrid;

    for (const handle of api.instances.values()) {
      if (handle.edgeMaterial) {
        handle.edgeMaterial.color.set(palette.edgeColor);
        handle.edgeMaterial.opacity = palette.edgeOpacity;
      }
    }
    api.root.traverse((object) => {
      if (object instanceof THREE.LineSegments && object.userData.isEdge) {
        const material = object.material as THREE.LineBasicMaterial;
        material.color.set(palette.edgeColor);
        material.opacity = palette.edgeOpacity;
      }
    });
  }, [tone]);

  // 6. Respect the OS "reduce motion" preference for auto-rotation.
  useEffect(() => {
    if (typeof window.matchMedia !== "function") {
      return;
    }
    const query = window.matchMedia("(prefers-reduced-motion: reduce)");
    const update = () => {
      reducedMotionRef.current = query.matches;
      setReducedMotion(query.matches);
    };
    update();
    query.addEventListener("change", update);
    return () => query.removeEventListener("change", update);
  }, []);

  // 7. Selection feedback + gizmo attachment + anchor markers (runs after the
  //    theme effect so a recoloured edge material still shows the highlight).
  useEffect(() => {
    const api = apiRef.current;
    if (!api) {
      return;
    }
    updateSelectionVisuals(
      api,
      isAssembly ? selectedInstanceId : null,
      isAssembly ? hiddenSet : EMPTY_HIDDEN_SET,
    );
    updateGizmoAttachment(
      api,
      isAssembly ? assembly : null,
      selectedInstanceId,
      selectedMovable,
      busy,
      gizmoMode,
      picking,
    );
    syncAnchorMarkers(
      api,
      isAssembly ? assembly : null,
      parts,
      picking && constraintPick ? constraintPick.kind : null,
      picking && constraintPick ? (constraintPick.a ?? null) : null,
      isAssembly ? hiddenSet : EMPTY_HIDDEN_SET,
    );
    // eslint-disable-next-line react-hooks/exhaustive-deps
  }, [
    item.kind,
    item.name,
    assembly,
    parts,
    geometryByPart,
    glbStates,
    tone,
    selectedInstanceId,
    hiddenSet,
    selectedMovable,
    busy,
    gizmoMode,
    constraintPick,
    picking,
  ]);

  // A stale drag error should not outlive the selection it belongs to.
  useEffect(() => {
    setGizmoError(null);
  }, [item.id, selectedInstanceId]);

  useEffect(() => {
    if (picking) {
      setSceneMenu(null);
    }
  }, [picking]);

  // --------------------------------------------------------------- view overlay

  const singleShape = shapeFromHash(hashString(item.name), 0);
  const singleGeometry = !isAssembly ? (geometryByPart.get(item.id) ?? null) : null;
  const singleState = singleGeometry ? glbStates[item.id] : undefined;
  const singleSignature = singleGeometry ? geometrySignature(singleGeometry) : null;
  const singleStateCurrent =
    singleGeometry !== null && singleState !== undefined && singleState.signature === singleSignature;
  const singleLoaded =
    singleGeometry !== null && singleStateCurrent && singleState.status === "loaded";
  const singleError =
    singleGeometry !== null && singleStateCurrent && singleState.status === "error"
      ? (singleState.message ?? "未知错误")
      : null;

  const missingPartCount =
    activeAssembly === null
      ? 0
      : activeAssembly.instances.filter(
          (instance) => !parts.some((part) => part.id === instance.partId),
        ).length;
  let summary: string;
  if (!isAssembly) {
    summary = `${SHAPE_LABELS[singleShape]}骨架`;
  } else if (activeAssembly === null || activeAssembly.instances.length === 0) {
    summary = "暂无实例";
  } else {
    summary = `${activeAssembly.instances.length} 个实例`;
    if (hiddenInstanceCount > 0) {
      summary += ` · 隐藏 ${hiddenInstanceCount} 个`;
    }
    if (activeAssembly.constraints.length > 0) {
      summary += ` · ${activeAssembly.constraints.length} 个约束`;
    }
    if (missingPartCount > 0) {
      summary += `（${missingPartCount} 个零件引用未解析）`;
    }
  }

  // Per-instance reality of an assembly: real GLB, placeholder, loading or failed.
  let realInstanceCount = 0;
  let placeholderInstanceCount = 0;
  let pendingInstanceCount = 0;
  let loadingGeometryPartCount = 0;
  const failedGeometryParts: Array<{ partId: string; name: string; message: string }> = [];
  if (isAssembly && activeAssembly !== null) {
    const seenParts = new Set<string>();
    for (const instance of activeAssembly.instances) {
      const geometry = geometryByPart.get(instance.partId);
      if (!geometry) {
        if (parts.some((part) => part.id === instance.partId)) {
          placeholderInstanceCount += 1;
        }
        continue;
      }
      const state = glbStates[instance.partId];
      const signature = geometrySignature(geometry);
      if (state && state.signature === signature && state.status === "loaded") {
        realInstanceCount += 1;
      } else if (state && state.signature === signature && state.status === "error") {
        // counted once per part in failedGeometryParts below
      } else {
        pendingInstanceCount += 1;
      }
      if (!seenParts.has(instance.partId)) {
        seenParts.add(instance.partId);
        if (state && state.signature === signature && state.status === "error") {
          failedGeometryParts.push({
            partId: instance.partId,
            name: parts.find((part) => part.id === instance.partId)?.name ?? instance.partId,
            message: state.message ?? "未知错误",
          });
        } else if (!state || state.signature !== signature || state.status === "loading") {
          loadingGeometryPartCount += 1;
        }
      }
    }
  }

  let captionSub: string;
  if (webglError !== null) {
    captionSub = "三维预览暂不可用 · WebGL 初始化失败";
  } else if (!isAssembly) {
    if (singleGeometry === null) {
      captionSub = `占位预览 · ${SHAPE_LABELS[singleShape]}`;
    } else if (singleLoaded) {
      captionSub = `Sculta · ${singleGeometry.triangles.toLocaleString("en-US")} 三角面 · ${describeGeometrySize(singleGeometry)}`;
    } else if (singleError !== null) {
      captionSub = "Sculta 真实几何加载失败 · 未使用占位模型";
    } else {
      captionSub = "正在加载 Sculta 真实几何…";
    }
  } else if (activeAssembly === null || activeAssembly.instances.length === 0) {
    captionSub = "暂无实例";
  } else {
    const bits: string[] = [];
    if (realInstanceCount > 0) {
      bits.push(`Sculta ×${realInstanceCount}`);
    }
    if (placeholderInstanceCount > 0) {
      bits.push(`占位 ×${placeholderInstanceCount}`);
    }
    if (pendingInstanceCount > 0) {
      bits.push(`加载中 ×${pendingInstanceCount}`);
    }
    bits.push(`${activeAssembly.instances.length} 实例`);
    if (hiddenInstanceCount > 0) {
      bits.push(`隐藏 ${hiddenInstanceCount}`);
    }
    if (activeAssembly.constraints.length > 0) {
      bits.push(`${activeAssembly.constraints.length} 约束`);
    }
    if (missingPartCount > 0) {
      bits.push(`${missingPartCount} 引用缺失`);
    }
    captionSub = bits.join(" · ");
  }

  const viewportAriaLabel =
    webglError !== null
      ? undefined
      : !isAssembly
        ? singleGeometry === null
          ? `占位三维预览：${item.name}，未生成几何。左键拖动旋转、右键拖动平移、滚轮缩放；右键单击打开视图菜单。`
          : singleLoaded
            ? `Sculta 真实三维几何：${item.name}，${singleGeometry.triangles} 个三角面，尺寸 ${describeGeometrySize(singleGeometry)}。左键拖动旋转、右键拖动平移、滚轮缩放；右键单击打开视图菜单。`
            : singleError !== null
              ? `零件 ${item.name} 的 Sculta 真实几何加载失败：${singleError}`
              : `正在加载零件 ${item.name} 的 Sculta 真实几何。`
        : `三维装配预览：${item.name}，${summary}${realInstanceCount > 0 ? `，其中 ${realInstanceCount} 个实例显示 Sculta 真实几何` : ""}${placeholderInstanceCount > 0 ? `，${placeholderInstanceCount} 个占位实例` : ""}。点击实例可选择，左键拖动旋转、右键拖动平移、滚轮缩放；右键单击打开实例或视图菜单。`;

  const sceneMenuInstance =
    sceneMenu?.instanceId && activeAssembly !== null
      ? (activeAssembly.instances.find(
          (instance) => instance.id === sceneMenu.instanceId,
        ) ?? null)
      : null;
  const sceneMenuTitle =
    sceneMenuInstance === null
      ? item.name
      : sceneMenuInstance.name.trim() === ""
        ? sceneMenuInstance.id
        : sceneMenuInstance.name;
  const hideSelectedShortcut = shortcutLabel(
    settings.shortcutOverrides,
    "hideSelected",
  );

  return (
    <div className={`viewport${picking ? " viewport--picking" : ""}`} data-tone={tone}>
      <div
        ref={hostRef}
        className="viewport-canvas-host"
        role={webglError === null ? "img" : undefined}
        aria-hidden={webglError !== null ? true : undefined}
        aria-label={viewportAriaLabel}
      />

      <div className="viewport-caption" aria-hidden="true">
        <span className="viewport-caption-name">{item.name}</span>
        <span className="viewport-caption-sub">{captionSub}</span>
      </div>

      {isAssembly && hiddenInstanceCount > 0 && !picking ? (
        <div className="viewport-hidden-indicator" role="status">
          <EyeOffIcon aria-hidden="true" />
          <span>已隐藏 {hiddenInstanceCount} 个</span>
          <button
            type="button"
            className="viewport-inline-action"
            onClick={showAllInstances}
          >
            全部显示
          </button>
        </div>
      ) : null}

      <div className="viewport-controls-hint" aria-hidden="true">
        {picking
          ? "点击锚点完成选择 · Esc 取消"
          : "左键旋转 · 右键拖动平移 · 滚轮缩放 · 右键单击菜单"}
      </div>

      {webglError !== null ? (
        <div className="viewport-error" role="alert">
          <AlertIcon aria-hidden="true" />
          <strong>无法初始化三维预览</strong>
          <p>{webglError}</p>
          <p className="viewport-error-more">
            项目树、标签页与设置仍可使用。请检查图形驱动或 WebView2 的 WebGL 支持。
          </p>
        </div>
      ) : (
        <>
          {!isAssembly && singleGeometry !== null && singleError === null && !singleLoaded ? (
            <div className="viewport-loading" role="status">
              <span className="spinner" aria-hidden="true" />
              <span>正在加载 Sculta 真实几何…</span>
            </div>
          ) : null}

          {!isAssembly && singleGeometry !== null && singleError !== null ? (
            <div className="viewport-error" role="alert">
              <AlertIcon aria-hidden="true" />
              <strong>Sculta 真实几何加载失败</strong>
              <p>{singleError}</p>
              <p className="viewport-error-more">
                未使用占位模型代替。可在「建模」中重新运行 Sculta，或刷新项目后重试。
              </p>
            </div>
          ) : null}

          {isAssembly && loadingGeometryPartCount > 0 ? (
            <div className="viewport-loading viewport-loading--corner" role="status">
              <span className="spinner" aria-hidden="true" />
              <span>正在加载真实几何（{loadingGeometryPartCount}）…</span>
            </div>
          ) : null}

          {isAssembly && failedGeometryParts.length > 0 ? (
            <div className="viewport-geometry-errors" role="alert">
              {failedGeometryParts.map((failure) => (
                <div key={failure.partId} className="viewport-geometry-error">
                  <AlertIcon aria-hidden="true" />
                  <div>
                    <strong>「{failure.name}」真实几何加载失败</strong>
                    <span>{failure.message}</span>
                  </div>
                </div>
              ))}
            </div>
          ) : null}

          {isAssembly && (activeAssembly === null || activeAssembly.instances.length === 0) ? (
            <div className="viewport-empty-model" role="status">
              <strong>装配体为空</strong>
              <span>从上方添加零件开始装配</span>
            </div>
          ) : null}

          {isAssembly &&
          activeAssembly !== null &&
          activeAssembly.instances.length > 0 &&
          visibleInstanceCount === 0 ? (
            <div
              className="viewport-empty-model viewport-empty-model--hidden"
              role="status"
            >
              <strong>所有实例已隐藏</strong>
              <span>显示全部或右键打开视图菜单，继续检查模型。</span>
              <button
                type="button"
                className="secondary-button viewport-empty-action"
                onClick={showAllInstances}
              >
                显示全部
              </button>
            </div>
          ) : null}

          {isAssembly && !picking && selectedInstance !== null && selectedVisible ? (
            <div className="viewport-selection-overlay">
              <div className="viewport-selection-toolbar">
                {selectedDriven ? (
                  <div className="viewport-selection-note" role="note">
                    {CONSTRAINED_INSTANCE_NOTE}
                  </div>
                ) : (
                  <div className="viewport-gizmo-tools" role="group" aria-label="实例变换工具">
                    <button
                      type="button"
                      className={`viewport-gizmo-mode${gizmoMode === "translate" ? " is-active" : ""}`}
                      aria-pressed={gizmoMode === "translate"}
                      disabled={busy}
                      onClick={() => setGizmoMode("translate")}
                    >
                      移动
                    </button>
                    <button
                      type="button"
                      className={`viewport-gizmo-mode${gizmoMode === "rotate" ? " is-active" : ""}`}
                      aria-pressed={gizmoMode === "rotate"}
                      disabled={busy}
                      onClick={() => setGizmoMode("rotate")}
                    >
                      旋转
                    </button>
                  </div>
                )}
                <button
                  type="button"
                  className="viewport-hide-button"
                  title={`隐藏选中实例（${hideSelectedShortcut}）`}
                  onClick={() => hideInstance(selectedInstance.id)}
                >
                  <EyeOffIcon aria-hidden="true" />
                  <span>隐藏</span>
                </button>
              </div>
              {gizmoError !== null ? (
                <div className="viewport-gizmo-error" role="alert">
                  <AlertIcon aria-hidden="true" />
                  <span>{gizmoError}</span>
                </div>
              ) : null}
            </div>
          ) : null}

        </>
      )}

      {sceneMenu !== null ? (
        <SceneContextMenu
          x={sceneMenu.x}
          y={sceneMenu.y}
          title={sceneMenuTitle}
          instance={
            sceneMenuInstance === null
              ? null
              : {
                  name: sceneMenuTitle,
                  hidden: hiddenSet.has(sceneMenuInstance.id),
                }
          }
          visibleInstanceCount={visibleInstanceCount}
          hiddenCount={hiddenInstanceCount}
          shortcutOverrides={settings.shortcutOverrides}
          onClose={() => setSceneMenu(null)}
          onHideInstance={
            sceneMenuInstance === null
              ? undefined
              : () => hideInstance(sceneMenuInstance.id)
          }
          onShowInstance={
            sceneMenuInstance === null
              ? undefined
              : () => showInstance(sceneMenuInstance.id)
          }
          onIsolateInstance={
            sceneMenuInstance === null
              ? undefined
              : () => isolateInstance(sceneMenuInstance.id)
          }
          onFocusInstance={
            sceneMenuInstance === null
              ? undefined
              : () =>
                  viewportControllerRef.current?.execute({
                    type: "focusInstance",
                    instanceId: sceneMenuInstance.id,
                  })
          }
          onShowAllHidden={showAllInstances}
          onViewCommand={(command) => {
            viewportControllerRef.current?.execute(command);
          }}
        />
      ) : null}
    </div>
  );
}
