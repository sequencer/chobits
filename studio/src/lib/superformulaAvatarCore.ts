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

export interface MetallicPaletteCore {
  key: MetallicPaletteKey;
  name: string;
  baseHex: number;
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

const randRange = (rng: () => number, min: number, max: number) => min + rng() * (max - min);
const randInt = (rng: () => number, min: number, max: number) => Math.floor(randRange(rng, min, max + 1));

function hexToHsl(hex: number): [number, number, number] {
  const r = ((hex >> 16) & 255) / 255;
  const g = ((hex >> 8) & 255) / 255;
  const b = (hex & 255) / 255;
  const max = Math.max(r, g, b);
  const min = Math.min(r, g, b);
  const l = (max + min) / 2;
  if (max === min) return [0, 0, l];
  const d = max - min;
  const s = l > 0.5 ? d / (2 - max - min) : d / (max + min);
  let h = 0;
  if (max === r) h = (g - b) / d + (g < b ? 6 : 0);
  else if (max === g) h = (b - r) / d + 2;
  else h = (r - g) / d + 4;
  return [h / 6, s, l];
}

function hslToHex(h: number, s: number, l: number): number {
  const hue = ((h % 1) + 1) % 1;
  const hue2rgb = (p: number, q: number, t: number) => {
    let tt = t;
    if (tt < 0) tt += 1;
    if (tt > 1) tt -= 1;
    if (tt < 1 / 6) return p + (q - p) * 6 * tt;
    if (tt < 1 / 2) return q;
    if (tt < 2 / 3) return p + (q - p) * (2 / 3 - tt) * 6;
    return p;
  };
  let r: number;
  let g: number;
  let b: number;
  if (s === 0) {
    r = g = b = l;
  } else {
    const q = l < 0.5 ? l * (1 + s) : l + s - l * s;
    const p = 2 * l - q;
    r = hue2rgb(p, q, hue + 1 / 3);
    g = hue2rgb(p, q, hue);
    b = hue2rgb(p, q, hue - 1 / 3);
  }
  return (Math.round(r * 255) << 16) | (Math.round(g * 255) << 8) | Math.round(b * 255);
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

export function resolveMetallicPaletteCore(seed: number): MetallicPaletteCore {
  const rng = createPRNG(seed ^ 0x517cc1b7);
  const chosenKey =
    METALLIC_PALETTE_KEYS[Math.floor(rng() * METALLIC_PALETTE_KEYS.length)] ?? 'cyan_magenta';

  if (chosenKey !== 'hsl_harmony') {
    const preset = METALLIC_PRESETS[chosenKey];
    const [h, s, l] = hexToHsl(preset.baseHex);
    const baseHex = hslToHex(
      (h + randRange(rng, -0.025, 0.025) + 1) % 1,
      Math.min(1, Math.max(0.65, s + randRange(rng, -0.05, 0.05))),
      Math.min(0.68, Math.max(0.45, l + randRange(rng, -0.04, 0.04))),
    );
    return {
      key: chosenKey,
      name: preset.name,
      baseHex,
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
  const baseHex = hslToHex(h0, randRange(rng, 0.78, 0.95), randRange(rng, 0.48, 0.6));
  const c1 = hslToHex((h0 + splitOffset) % 1, 0.92, 0.58);
  const c2 = hslToHex((h0 + 1 - splitOffset) % 1, 0.88, 0.52);
  const c3 = hslToHex((h0 + 0.08) % 1, 0.85, 0.28);
  const c4 = hslToHex((h0 + 0.5) % 1, 0.8, 0.82);

  return {
    key: 'hsl_harmony',
    name: '自由全色域算法',
    baseHex,
    strips: [0xffffff, c1, c2, c3, c4],
    iridescence: randRange(rng, 0.86, 1.0),
    iridescenceIOR: Number(randRange(rng, 1.28, 1.48).toFixed(2)),
    iridescenceRange: [Math.floor(randRange(rng, 140, 260)), Math.floor(randRange(rng, 460, 660))],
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
  const sum =
    Math.pow(Math.abs(Math.cos((m * angle) / 4) / a), n2) +
    Math.pow(Math.abs(Math.sin((m * angle) / 4) / b), n3);
  if (sum === 0) return 0;
  const r = Math.pow(sum, -1 / n1);
  return Number.isFinite(r) ? Math.min(r, 7.5) : 0;
}

/** Derive render style and 3D Gielis superformula morphology purely from seed. */
export function deriveSuperformulaParams(seed: number): SuperformulaParams {
  const rng = createPRNG(seed);
  const effectiveStyle: SuperformulaStyle = rng() < 0.35 ? 'glass' : 'metal';
  const archetypeIndex = Math.floor(rng() * 4);

  const specs = [
    { name: '星芒液态', p1: [5, 9, 0.38, 1.35, 2.0, 6.5, 2.0, 6.5], p2: [4, 8, 0.45, 1.75, 1.6, 5.8, 1.6, 5.8], tw: [-0.55, 0.55], rf: [0, 0], ra: [0, 0] },
    { name: '褶皱花瓣', p1: [4, 8, 0.65, 2.2, 1.4, 5.2, 1.4, 5.2], p2: [8, 16, 0.8, 2.6, 1.5, 5.4, 1.5, 5.4], tw: [-1.35, 1.35], rf: [18, 32], ra: [0.035, 0.08] },
    { name: '螺旋折壳', p1: [3, 6, 0.55, 1.65, 1.2, 4.2, 2.4, 6.8], p2: [5, 12, 0.7, 2.1, 1.4, 4.8, 1.8, 5.5], tw: [1.15, 2.35], rf: [20, 36], ra: [0.025, 0.06] },
    { name: '雕塑繁花', p1: [6, 11, 0.85, 2.5, 1.6, 5.6, 1.6, 5.6], p2: [6, 12, 0.75, 2.3, 1.4, 5.0, 1.4, 5.0], tw: [-0.95, 0.95], rf: [14, 24], ra: [0.02, 0.055] },
  ] as const;
  const s = specs[archetypeIndex] ?? specs[3];
  const mkSet = (a: readonly number[]): SuperformulaExponentSet => ({
    m: randInt(rng, a[0]!, a[1]!),
    n1: Number(randRange(rng, a[2]!, a[3]!).toFixed(2)),
    n2: Number(randRange(rng, a[4]!, a[5]!).toFixed(2)),
    n3: Number(randRange(rng, a[6]!, a[7]!).toFixed(2)),
  });
  const p1 = mkSet(s.p1);
  const p2 = mkSet(s.p2);
  const twist =
    archetypeIndex === 2
      ? Number(((rng() < 0.5 ? 1 : -1) * randRange(rng, s.tw[0], s.tw[1])).toFixed(2))
      : Number(randRange(rng, s.tw[0], s.tw[1]).toFixed(2));
  const rippleFreq = s.rf[1] > 0 ? randInt(rng, s.rf[0], s.rf[1]) : 0;
  const rippleAmp = s.ra[1] > 0 ? Number(randRange(rng, s.ra[0], s.ra[1]).toFixed(3)) : 0;
  return { effectiveStyle, archetypeName: s.name, p1, p2, twist, rippleFreq, rippleAmp };
}

export function deriveAvatarRotation(seed: number): [number, number, number] {
  const rng = createPRNG(seed ^ 0x12345678);
  return [
    randRange(rng, -0.55, 0.55),
    randRange(rng, -Math.PI, Math.PI),
    randRange(rng, -0.35, 0.35),
  ];
}

export function avatarSeed(address: string): number {
  return stringToSeed(address.trim() || 'anonymous');
}

const svgAvatarCache = new Map<number, string>();

export function buildFallbackSvgDataUri(
  params: SuperformulaParams,
  palette: Pick<MetallicPaletteCore, 'baseHex' | 'strips'>,
  seed: number,
): string {
  const isGlass = params.effectiveStyle === 'glass';
  const bg = isGlass ? '#05070c' : '#ffffff';
  const baseHex = `#${palette.baseHex.toString(16).padStart(6, '0')}`;
  const accentHex = `#${(palette.strips[1] ?? 0x38bdf8).toString(16).padStart(6, '0')}`;
  const hiHex = `#${(palette.strips[2] ?? 0xf472b6).toString(16).padStart(6, '0')}`;

  const steps = 96;
  let maxR = 0;
  const xs = new Float64Array(steps);
  const ys = new Float64Array(steps);
  const rotOffset = deriveAvatarRotation(seed)[1];

  for (let i = 0; i < steps; i++) {
    const theta = -Math.PI + (i / steps) * Math.PI * 2;
    const r1 = superformula(theta, params.p1.m, params.p1.n1, params.p1.n2, params.p1.n3);
    const r = params.rippleAmp > 0 ? r1 * (1 + params.rippleAmp * Math.sin(params.rippleFreq * theta)) : r1;
    const x = r * Math.cos(theta + rotOffset);
    const y = r * Math.sin(theta + rotOffset);
    xs[i] = x;
    ys[i] = y;
    const h = Math.hypot(x, y);
    if (h > maxR) maxR = h;
  }

  const norm = maxR > 0 ? 44 / maxR : 1;
  const points = new Array<string>(steps);
  for (let i = 0; i < steps; i++) {
    points[i] = `${(64 + xs[i]! * norm).toFixed(2)},${(64 + ys[i]! * norm).toFixed(2)}`;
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

// Keep placeholders available for SSR, loading and browsers without worker WebGL.
export function getAvatarSvgDataUri(seed: number): string {
  const cached = svgAvatarCache.get(seed);
  if (cached) {
    svgAvatarCache.delete(seed);
    svgAvatarCache.set(seed, cached);
    return cached;
  }
  const uri = buildFallbackSvgDataUri(deriveSuperformulaParams(seed), resolveMetallicPaletteCore(seed), seed);
  if (svgAvatarCache.size >= 256) svgAvatarCache.delete(svgAvatarCache.keys().next().value!);
  svgAvatarCache.set(seed, uri);
  return uri;
}
