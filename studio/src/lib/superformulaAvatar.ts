import * as THREE from 'three';

export type SuperformulaStyle = 'metal' | 'glass';

export type MetallicPaletteKey =
  | 'cyan_magenta'
  | 'electric_violet'
  | 'copper_coral'
  | 'emerald_gold'
  | 'rose_pearl'
  | 'hsl_harmony';

export interface SuperformulaExponentSet {
  m: number;
  n1: number;
  n2: number;
  n3: number;
}

export interface SuperformulaParams {
  effectiveStyle: SuperformulaStyle;
  archetypeName: string;
  p1: SuperformulaExponentSet;
  p2: SuperformulaExponentSet;
  twist: number;
  rippleFreq: number;
  rippleAmp: number;
}

export interface MetallicPalette {
  key: MetallicPaletteKey;
  name: string;
  baseColor: THREE.Color;
  strips: number[];
  iridescence: number;
  iridescenceIOR: number;
  iridescenceRange: [number, number];
  metalness: number;
  roughness: number;
  clearcoat: number;
}

interface MetallicPreset {
  name: string;
  baseHex: number;
  strips: number[];
  iridescenceIOR: number;
  iridescenceRange: [number, number];
  metalness: number;
  roughness: number;
  clearcoat: number;
}

/** Deterministic FNV-1a 32-bit seed hash from an arbitrary identity string. */
export function stringToSeed(str: string): number {
  let h = 2166136261 >>> 0;
  for (let i = 0; i < str.length; i++) {
    h ^= str.charCodeAt(i);
    h = Math.imul(h, 16777619);
  }
  return h >>> 0;
}

/** Mulberry32 deterministic PRNG in [0, 1). */
export function createPRNG(seed: number): () => number {
  let s = seed >>> 0;
  return () => {
    s = (s + 0x6d2b79f5) >>> 0;
    let t = Math.imul(s ^ (s >>> 15), 1 | s);
    t = (t + Math.imul(t ^ (t >>> 7), 61 | t)) ^ t;
    return ((t ^ (t >>> 14)) >>> 0) / 4294967296;
  };
}

function randRange(rng: () => number, min: number, max: number): number {
  return min + rng() * (max - min);
}

function randInt(rng: () => number, min: number, max: number): number {
  return Math.floor(randRange(rng, min, max + 1));
}

const METALLIC_PALETTE_KEYS: readonly MetallicPaletteKey[] = [
  'cyan_magenta',
  'electric_violet',
  'copper_coral',
  'emerald_gold',
  'rose_pearl',
  'hsl_harmony',
];

const METALLIC_PRESETS: Record<Exclude<MetallicPaletteKey, 'hsl_harmony'>, MetallicPreset> = {
  cyan_magenta: {
    name: '冰青品红',
    baseHex: 0x22d3ee,
    strips: [0xffffff, 0x00f5ff, 0xff1e9c, 0x1d4ed8, 0xe0f2fe],
    iridescenceIOR: 1.42,
    iridescenceRange: [210, 540],
    metalness: 0.95,
    roughness: 0.16,
    clearcoat: 1.0,
  },
  electric_violet: {
    name: '电光紫罗兰',
    baseHex: 0x7c3aed,
    strips: [0xffffff, 0xa855f7, 0x38bdf8, 0x3b0764, 0xe9d5ff],
    iridescenceIOR: 1.36,
    iridescenceRange: [260, 620],
    metalness: 0.96,
    roughness: 0.17,
    clearcoat: 0.95,
  },
  copper_coral: {
    name: '赤铜橘焰',
    baseHex: 0xf97316,
    strips: [0xffffff, 0xff5a1f, 0xdc2626, 0x67e8f9, 0xffedd5],
    iridescenceIOR: 1.32,
    iridescenceRange: [150, 480],
    metalness: 0.94,
    roughness: 0.18,
    clearcoat: 0.92,
  },
  emerald_gold: {
    name: '极光翡翠',
    baseHex: 0x10b981,
    strips: [0xffffff, 0x14b8a6, 0x84cc16, 0xfacc15, 0x064e3b],
    iridescenceIOR: 1.38,
    iridescenceRange: [180, 520],
    metalness: 0.95,
    roughness: 0.16,
    clearcoat: 0.95,
  },
  rose_pearl: {
    name: '玫瑰液银',
    baseHex: 0xf472b6,
    strips: [0xffffff, 0xfbcfe8, 0xe2e8f0, 0x701a75, 0xfde68a],
    iridescenceIOR: 1.3,
    iridescenceRange: [200, 500],
    metalness: 0.93,
    roughness: 0.15,
    clearcoat: 1.0,
  },
};

/** Resolve deterministic metallic coating & studio reflection palette purely from seed. */
export function resolveMetallicPalette(seed: number): MetallicPalette {
  const rng = createPRNG(seed ^ 0x517cc1b7);
  const chosenKey =
    METALLIC_PALETTE_KEYS[Math.floor(rng() * METALLIC_PALETTE_KEYS.length)] ?? 'cyan_magenta';

  if (chosenKey !== 'hsl_harmony') {
    const preset = METALLIC_PRESETS[chosenKey];
    const baseColor = new THREE.Color(preset.baseHex);
    const hsl = { h: 0, s: 0, l: 0 };
    baseColor.getHSL(hsl);
    baseColor.setHSL(
      (hsl.h + randRange(rng, -0.025, 0.025) + 1) % 1,
      Math.min(1, Math.max(0.65, hsl.s + randRange(rng, -0.05, 0.05))),
      Math.min(0.68, Math.max(0.45, hsl.l + randRange(rng, -0.04, 0.04))),
    );

    return {
      key: chosenKey,
      name: preset.name,
      baseColor,
      strips: preset.strips,
      iridescence: randRange(rng, 0.88, 1.0),
      iridescenceIOR: preset.iridescenceIOR,
      iridescenceRange: preset.iridescenceRange,
      metalness: Math.min(0.97, Math.max(0.92, preset.metalness + randRange(rng, -0.02, 0.02))),
      roughness: Math.min(0.24, Math.max(0.14, preset.roughness + randRange(rng, -0.02, 0.03))),
      clearcoat: preset.clearcoat,
    };
  }

  const h0 = rng();
  const splitOffset = rng() < 0.5 ? 0.33 : 0.42;
  const h1 = (h0 + splitOffset) % 1;
  const h2 = (h0 + 1 - splitOffset) % 1;
  const h3 = (h0 + 0.08) % 1;

  const baseColor = new THREE.Color().setHSL(
    h0,
    randRange(rng, 0.78, 0.95),
    randRange(rng, 0.48, 0.6),
  );
  const c1 = new THREE.Color().setHSL(h1, 0.92, 0.58).getHex();
  const c2 = new THREE.Color().setHSL(h2, 0.88, 0.52).getHex();
  const c3 = new THREE.Color().setHSL(h3, 0.85, 0.28).getHex();
  const c4 = new THREE.Color().setHSL((h0 + 0.5) % 1, 0.8, 0.82).getHex();

  const minThick = Math.floor(randRange(rng, 140, 260));
  const maxThick = Math.floor(randRange(rng, 460, 660));

  return {
    key: 'hsl_harmony',
    name: '自由全色域算法',
    baseColor,
    strips: [0xffffff, c1, c2, c3, c4],
    iridescence: randRange(rng, 0.86, 1.0),
    iridescenceIOR: Number(randRange(rng, 1.28, 1.48).toFixed(2)),
    iridescenceRange: [minThick, maxThick],
    metalness: Number(randRange(rng, 0.92, 0.97).toFixed(2)),
    roughness: Number(randRange(rng, 0.14, 0.23).toFixed(2)),
    clearcoat: Number(randRange(rng, 0.82, 1.0).toFixed(2)),
  };
}

/** Johan Gielis radial superformula with divergence clamping. */
export function superformula(
  angle: number,
  m: number,
  n1: number,
  n2: number,
  n3: number,
  a = 1,
  b = 1,
): number {
  const part1 = Math.pow(Math.abs(Math.cos((m * angle) / 4) / a), n2);
  const part2 = Math.pow(Math.abs(Math.sin((m * angle) / 4) / b), n3);
  const sum = part1 + part2;
  if (sum === 0) return 0;
  const r = Math.pow(sum, -1 / n1);
  return Number.isFinite(r) ? Math.min(r, 7.5) : 0;
}

/** Derive render style and 3D Gielis superformula morphology purely from seed. */
export function deriveSuperformulaParams(seed: number): SuperformulaParams {
  const rng = createPRNG(seed);
  const effectiveStyle: SuperformulaStyle = rng() < 0.35 ? 'glass' : 'metal';
  const archetypeIndex = Math.floor(rng() * 4);

  let archetypeName: string;
  let p1: SuperformulaExponentSet;
  let p2: SuperformulaExponentSet;
  let twist: number;
  let rippleFreq: number;
  let rippleAmp: number;

  if (archetypeIndex === 0) {
    archetypeName = '星芒液态';
    p1 = {
      m: randInt(rng, 5, 9),
      n1: Number(randRange(rng, 0.38, 1.35).toFixed(2)),
      n2: Number(randRange(rng, 2.0, 6.5).toFixed(2)),
      n3: Number(randRange(rng, 2.0, 6.5).toFixed(2)),
    };
    p2 = {
      m: randInt(rng, 4, 8),
      n1: Number(randRange(rng, 0.45, 1.75).toFixed(2)),
      n2: Number(randRange(rng, 1.6, 5.8).toFixed(2)),
      n3: Number(randRange(rng, 1.6, 5.8).toFixed(2)),
    };
    twist = Number(randRange(rng, -0.55, 0.55).toFixed(2));
    rippleFreq = 0;
    rippleAmp = 0;
  } else if (archetypeIndex === 1) {
    archetypeName = '褶皱花瓣';
    p1 = {
      m: randInt(rng, 4, 8),
      n1: Number(randRange(rng, 0.65, 2.2).toFixed(2)),
      n2: Number(randRange(rng, 1.4, 5.2).toFixed(2)),
      n3: Number(randRange(rng, 1.4, 5.2).toFixed(2)),
    };
    p2 = {
      m: randInt(rng, 8, 16),
      n1: Number(randRange(rng, 0.8, 2.6).toFixed(2)),
      n2: Number(randRange(rng, 1.5, 5.4).toFixed(2)),
      n3: Number(randRange(rng, 1.5, 5.4).toFixed(2)),
    };
    twist = Number(randRange(rng, -1.35, 1.35).toFixed(2));
    rippleFreq = randInt(rng, 18, 32);
    rippleAmp = Number(randRange(rng, 0.035, 0.08).toFixed(3));
  } else if (archetypeIndex === 2) {
    archetypeName = '螺旋折壳';
    p1 = {
      m: randInt(rng, 3, 6),
      n1: Number(randRange(rng, 0.55, 1.65).toFixed(2)),
      n2: Number(randRange(rng, 1.2, 4.2).toFixed(2)),
      n3: Number(randRange(rng, 2.4, 6.8).toFixed(2)),
    };
    p2 = {
      m: randInt(rng, 5, 12),
      n1: Number(randRange(rng, 0.7, 2.1).toFixed(2)),
      n2: Number(randRange(rng, 1.4, 4.8).toFixed(2)),
      n3: Number(randRange(rng, 1.8, 5.5).toFixed(2)),
    };
    const dir = rng() < 0.5 ? 1 : -1;
    twist = Number((dir * randRange(rng, 1.15, 2.35)).toFixed(2));
    rippleFreq = randInt(rng, 20, 36);
    rippleAmp = Number(randRange(rng, 0.025, 0.06).toFixed(3));
  } else {
    archetypeName = '雕塑繁花';
    p1 = {
      m: randInt(rng, 6, 11),
      n1: Number(randRange(rng, 0.85, 2.5).toFixed(2)),
      n2: Number(randRange(rng, 1.6, 5.6).toFixed(2)),
      n3: Number(randRange(rng, 1.6, 5.6).toFixed(2)),
    };
    p2 = {
      m: randInt(rng, 6, 12),
      n1: Number(randRange(rng, 0.75, 2.3).toFixed(2)),
      n2: Number(randRange(rng, 1.4, 5.0).toFixed(2)),
      n3: Number(randRange(rng, 1.4, 5.0).toFixed(2)),
    };
    twist = Number(randRange(rng, -0.95, 0.95).toFixed(2));
    rippleFreq = randInt(rng, 14, 24);
    rippleAmp = Number(randRange(rng, 0.02, 0.055).toFixed(3));
  }

  return { effectiveStyle, archetypeName, p1, p2, twist, rippleFreq, rippleAmp };
}

/** Build normalized spherical-product 3D Gielis superformula BufferGeometry. */
export function createSupershapeGeometry(
  params: SuperformulaParams,
  resolution = 144,
): THREE.BufferGeometry {
  const { p1, p2, twist, rippleFreq, rippleAmp } = params;
  const vertices: number[] = [];
  const uvs: number[] = [];
  const indices: number[] = [];

  for (let i = 0; i <= resolution; i++) {
    const v = i / resolution;
    const phi = -Math.PI / 2 + v * Math.PI;
    const r2 = superformula(phi, p2.m, p2.n1, p2.n2, p2.n3);
    const cosPhi = Math.cos(phi);
    const sinPhi = Math.sin(phi);

    for (let j = 0; j <= resolution; j++) {
      const u = j / resolution;
      const theta = -Math.PI + u * Math.PI * 2;
      const r1 = superformula(theta, p1.m, p1.n1, p1.n2, p1.n3);

      const twistedTheta = theta + phi * twist;
      const ripple = rippleAmp > 0 ? 1 + rippleAmp * Math.sin(rippleFreq * theta) : 1;
      const r1Mod = r1 * ripple;

      const x = r1Mod * Math.cos(twistedTheta) * r2 * cosPhi;
      const y = r1Mod * Math.sin(twistedTheta) * r2 * cosPhi;
      const z = r2 * sinPhi;

      vertices.push(x, y, z);
      uvs.push(u, v);
    }
  }

  const stride = resolution + 1;
  for (let i = 0; i < resolution; i++) {
    for (let j = 0; j < resolution; j++) {
      const a = i * stride + j;
      const b = a + stride;
      const c = a + 1;
      const d = b + 1;
      indices.push(a, c, b, b, c, d);
    }
  }

  const geometry = new THREE.BufferGeometry();
  geometry.setAttribute('position', new THREE.Float32BufferAttribute(vertices, 3));
  geometry.setAttribute('uv', new THREE.Float32BufferAttribute(uvs, 2));
  geometry.setIndex(indices);
  geometry.computeVertexNormals();
  geometry.center();

  geometry.computeBoundingSphere();
  const radius = geometry.boundingSphere ? geometry.boundingSphere.radius : 1;
  const scale = 1.65 / (radius || 1);
  geometry.scale(scale, scale, scale);

  return geometry;
}

/** Deterministic initial 3D orientation Euler angles from seed. */
export function deriveAvatarRotation(seed: number): [number, number, number] {
  const orientRng = createPRNG(seed ^ 0x12345678);
  return [
    randRange(orientRng, -0.55, 0.55),
    randRange(orientRng, -Math.PI, Math.PI),
    randRange(orientRng, -0.35, 0.35),
  ];
}

function createMicroGrainBumpMap(size = 256): THREE.DataTexture {
  const data = new Uint8Array(size * size * 4);
  const rng = createPRNG(0xa5a5f0f0);
  for (let i = 0; i < data.length; i += 4) {
    const v = Math.floor(110 + rng() * 36);
    data[i] = v;
    data[i + 1] = v;
    data[i + 2] = v;
    data[i + 3] = 255;
  }
  const texture = new THREE.DataTexture(data, size, size, THREE.RGBAFormat);
  texture.wrapS = THREE.RepeatWrapping;
  texture.wrapT = THREE.RepeatWrapping;
  texture.repeat.set(6, 6);
  texture.needsUpdate = true;
  return texture;
}

function createStudioEnvMap(
  renderer: THREE.WebGLRenderer,
  seed: number,
  style: SuperformulaStyle,
  stripColors: readonly number[],
): THREE.WebGLRenderTarget {
  const rng = createPRNG(seed ^ 0x9e3779b9);
  const pmremGenerator = new THREE.PMREMGenerator(renderer);
  pmremGenerator.compileEquirectangularShader();

  const envScene = new THREE.Scene();
  envScene.background = new THREE.Color(style === 'glass' ? 0x000000 : 0x0d0f14);

  const palette: readonly number[] =
    style === 'glass' ? [0xffffff, 0xffffff, 0x00f0ff, 0xff2a55, 0x00ff66, 0x3b82f6] : stripColors;

  const stripGeo = new THREE.PlaneGeometry(11, 2.4);
  const stripMats: THREE.MeshBasicMaterial[] = [];
  const stripCount = 10;

  for (let i = 0; i < stripCount; i++) {
    const hex = palette[i % palette.length] ?? 0xffffff;
    const intensity = style === 'glass' ? randRange(rng, 3.6, 4.5) : randRange(rng, 3.0, 4.2);

    const mat = new THREE.MeshBasicMaterial({
      color: new THREE.Color(hex).multiplyScalar(intensity),
      side: THREE.DoubleSide,
    });
    stripMats.push(mat);

    const strip = new THREE.Mesh(stripGeo, mat);
    const angle = (i / stripCount) * Math.PI * 2 + randRange(rng, -0.25, 0.25);
    const height = randRange(rng, -5.8, 5.8);
    const dist = 8.5;
    strip.position.set(Math.cos(angle) * dist, height, Math.sin(angle) * dist);
    strip.lookAt(0, 0, 0);
    envScene.add(strip);
  }

  const envRT = pmremGenerator.fromScene(envScene, 0.02);

  stripGeo.dispose();
  for (const m of stripMats) {
    m.dispose();
  }
  pmremGenerator.dispose();

  return envRT;
}

interface OffscreenRenderRig {
  scene: THREE.Scene;
  camera: THREE.PerspectiveCamera;
  renderer: THREE.WebGLRenderer;
  microGrainBumpMap: THREE.DataTexture;
  thumbCanvas: HTMLCanvasElement;
  thumbCtx: CanvasRenderingContext2D;
}

const AVATAR_SIZE = 256;
const avatarCache = new Map<string, string>();
let renderRig: OffscreenRenderRig | null = null;
let webglUnavailable = false;

function ensureRenderRig(): OffscreenRenderRig | null {
  if (renderRig) return renderRig;
  if (webglUnavailable || typeof document === 'undefined') return null;

  try {
    const glCanvas = document.createElement('canvas');
    glCanvas.width = AVATAR_SIZE * 2;
    glCanvas.height = AVATAR_SIZE * 2;

    const renderer = new THREE.WebGLRenderer({
      canvas: glCanvas,
      antialias: true,
      alpha: false,
      preserveDrawingBuffer: true,
      powerPreference: 'high-performance',
    });
    renderer.setPixelRatio(2);
    renderer.setSize(AVATAR_SIZE, AVATAR_SIZE, false);
    renderer.toneMapping = THREE.ACESFilmicToneMapping;
    renderer.toneMappingExposure = 1.22;

    const scene = new THREE.Scene();
    const camera = new THREE.PerspectiveCamera(40, 1, 0.1, 100);
    camera.position.set(0, 0.25, 5.15);
    camera.lookAt(0, 0, 0);

    const keyLight = new THREE.DirectionalLight(0xffffff, 1.15);
    keyLight.position.set(4, 6, 5);
    scene.add(keyLight);

    const microGrainBumpMap = createMicroGrainBumpMap(256);

    const thumbCanvas = document.createElement('canvas');
    thumbCanvas.width = AVATAR_SIZE;
    thumbCanvas.height = AVATAR_SIZE;
    const thumbCtx = thumbCanvas.getContext('2d');
    if (!thumbCtx) {
      renderer.dispose();
      microGrainBumpMap.dispose();
      webglUnavailable = true;
      return null;
    }

    renderRig = { scene, camera, renderer, microGrainBumpMap, thumbCanvas, thumbCtx };
    return renderRig;
  } catch {
    webglUnavailable = true;
    return null;
  }
}

function buildFallbackSvgDataUri(
  params: SuperformulaParams,
  palette: MetallicPalette,
  seed: number,
): string {
  const isGlass = params.effectiveStyle === 'glass';
  const bg = isGlass ? '#05070c' : '#ffffff';
  const baseHex = `#${palette.baseColor.getHexString()}`;
  const accentHex = `#${(palette.strips[1] ?? 0x38bdf8).toString(16).padStart(6, '0')}`;
  const hiHex = `#${(palette.strips[2] ?? 0xf472b6).toString(16).padStart(6, '0')}`;

  const steps = 96;
  const points: string[] = [];
  let maxR = 0;
  const samples: { x: number; y: number }[] = [];
  const rotOffset = deriveAvatarRotation(seed)[1];

  for (let i = 0; i < steps; i++) {
    const theta = -Math.PI + (i / steps) * Math.PI * 2;
    const r1 = superformula(theta, params.p1.m, params.p1.n1, params.p1.n2, params.p1.n3);
    const ripple =
      params.rippleAmp > 0 ? 1 + params.rippleAmp * Math.sin(params.rippleFreq * theta) : 1;
    const r = r1 * ripple;
    const x = r * Math.cos(theta + rotOffset);
    const y = r * Math.sin(theta + rotOffset);
    maxR = Math.max(maxR, Math.hypot(x, y));
    samples.push({ x, y });
  }

  const norm = maxR > 0 ? 44 / maxR : 1;
  for (const s of samples) {
    points.push(`${(64 + s.x * norm).toFixed(2)},${(64 + s.y * norm).toFixed(2)}`);
  }

  const gradId = `g-${seed.toString(16)}`;
  const svg =
    `<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 128 128" width="128" height="128">` +
    `<defs><radialGradient id="${gradId}" cx="35%" cy="30%" r="72%">` +
    `<stop offset="0%" stop-color="#ffffff" stop-opacity="${isGlass ? '0.9' : '0.85'}"/>` +
    `<stop offset="45%" stop-color="${isGlass ? '#00f0ff' : baseHex}" stop-opacity="${isGlass ? '0.68' : '1'}"/>` +
    `<stop offset="80%" stop-color="${isGlass ? '#ff2a55' : accentHex}" stop-opacity="0.92"/>` +
    `<stop offset="100%" stop-color="${isGlass ? '#3b82f6' : hiHex}" stop-opacity="0.96"/>` +
    `</radialGradient></defs>` +
    `<rect width="128" height="128" fill="${bg}"/>` +
    `<polygon points="${points.join(' ')}" fill="url(#${gradId})" stroke="${isGlass ? '#7dd3fc' : baseHex}" stroke-opacity="0.55" stroke-width="1.6"/>` +
    `</svg>`;

  return `data:image/svg+xml;utf8,${encodeURIComponent(svg)}`;
}

export interface MountedAvatarScene {
  input: string;
  seed: number;
  params: SuperformulaParams;
  metallicPalette: MetallicPalette;
  initialRotation: [number, number, number];
  mesh: THREE.Mesh;
  dispose: () => void;
}

/**
 * Mount the deterministic 3D Johan Gielis Superformula mesh, procedural studio HDRI
 * reflections, and physical metal/dispersive-glass material into a WebGL scene.
 */
export function mountIdentityAvatarScene(
  renderer: THREE.WebGLRenderer,
  scene: THREE.Scene,
  rawIdentity: string,
  sharedBumpMap?: THREE.DataTexture,
): MountedAvatarScene {
  const input = (rawIdentity || 'anonymous').trim() || 'anonymous';
  const seed = stringToSeed(input);
  const params = deriveSuperformulaParams(seed);
  const metallicPalette = resolveMetallicPalette(seed);
  const initialRotation = deriveAvatarRotation(seed);

  const geometry = createSupershapeGeometry(params, 144);
  const envRT = createStudioEnvMap(
    renderer,
    seed,
    params.effectiveStyle,
    metallicPalette.strips,
  );
  scene.background = new THREE.Color(params.effectiveStyle === 'glass' ? 0x000000 : 0xffffff);
  scene.environment = envRT.texture;

  const localBumpMap = sharedBumpMap ? null : createMicroGrainBumpMap(256);
  const bumpMap = sharedBumpMap ?? localBumpMap!;

  let material: THREE.MeshPhysicalMaterial;
  if (params.effectiveStyle === 'glass') {
    material = new THREE.MeshPhysicalMaterial({
      color: 0xffffff,
      metalness: 0.08,
      roughness: 0.04,
      transmission: 1.0,
      ior: 1.5,
      thickness: 1.8,
      dispersion: 4.5,
      clearcoat: 1.0,
      clearcoatRoughness: 0.04,
      envMapIntensity: 2.0,
    });
  } else {
    material = new THREE.MeshPhysicalMaterial({
      color: metallicPalette.baseColor,
      metalness: metallicPalette.metalness,
      roughness: metallicPalette.roughness,
      iridescence: metallicPalette.iridescence,
      iridescenceIOR: metallicPalette.iridescenceIOR,
      iridescenceThicknessRange: metallicPalette.iridescenceRange,
      clearcoat: metallicPalette.clearcoat,
      clearcoatRoughness: 0.08,
      bumpMap,
      bumpScale: 0.012,
      envMapIntensity: 1.65,
    });
  }

  const mesh = new THREE.Mesh(geometry, material);
  mesh.rotation.set(initialRotation[0], initialRotation[1], initialRotation[2]);
  scene.add(mesh);

  const dispose = (): void => {
    scene.remove(mesh);
    scene.environment = null;
    geometry.dispose();
    material.dispose();
    envRT.dispose();
    if (localBumpMap) localBumpMap.dispose();
  };

  return {
    input,
    seed,
    params,
    metallicPalette,
    initialRotation,
    mesh,
    dispose,
  };
}

/**
 * Generate and cache a deterministic 256px avatar Data URI from an identity string,
 * using the 3D Johan Gielis Superformula + physical metal/dispersive-glass pipeline
 * with zero external options.
 */
export function getAvatarDataUri(rawIdentity: string): string {
  const input = (rawIdentity || 'anonymous').trim() || 'anonymous';
  const cached = avatarCache.get(input);
  if (cached) return cached;

  const seed = stringToSeed(input);
  const params = deriveSuperformulaParams(seed);
  const metallicPalette = resolveMetallicPalette(seed);

  const rig = ensureRenderRig();
  if (!rig) {
    const svgUri = buildFallbackSvgDataUri(params, metallicPalette, seed);
    avatarCache.set(input, svgUri);
    return svgUri;
  }

  let mounted: MountedAvatarScene | null = null;

  try {
    mounted = mountIdentityAvatarScene(
      rig.renderer,
      rig.scene,
      input,
      rig.microGrainBumpMap,
    );

    rig.renderer.render(rig.scene, rig.camera);

    const srcCanvas = rig.renderer.domElement;
    rig.thumbCtx.clearRect(0, 0, AVATAR_SIZE, AVATAR_SIZE);
    rig.thumbCtx.drawImage(
      srcCanvas,
      0,
      0,
      srcCanvas.width,
      srcCanvas.height,
      0,
      0,
      AVATAR_SIZE,
      AVATAR_SIZE,
    );

    const webp = rig.thumbCanvas.toDataURL('image/webp', 0.88);
    const dataUrl = webp.startsWith('data:image/webp')
      ? webp
      : rig.thumbCanvas.toDataURL('image/png');

    avatarCache.set(input, dataUrl);
    return dataUrl;
  } catch {
    const svgUri = buildFallbackSvgDataUri(params, metallicPalette, seed);
    avatarCache.set(input, svgUri);
    return svgUri;
  } finally {
    if (mounted) mounted.dispose();
  }
}

export function clearAvatarCacheForTests(): void {
  avatarCache.clear();
}
