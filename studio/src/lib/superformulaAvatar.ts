import * as THREE from 'three';
import {
  createPRNG,
  deriveAvatarRotation,
  deriveSuperformulaParams,
  resolveMetallicPaletteCore,
  superformula,
  type MetallicPaletteKey,
  type SuperformulaParams,
  type SuperformulaStyle,
} from './superformulaAvatarCore';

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

const randRange = (rng: () => number, min: number, max: number) => min + rng() * (max - min);

/** Resolve deterministic metallic coating & studio reflection palette purely from seed. */
export function resolveMetallicPalette(seed: number): MetallicPalette {
  const core = resolveMetallicPaletteCore(seed);
  return {
    key: core.key,
    name: core.name,
    baseColor: new THREE.Color(core.baseHex),
    strips: core.strips,
    iridescence: core.iridescence,
    iridescenceIOR: core.iridescenceIOR,
    iridescenceRange: core.iridescenceRange,
    metalness: core.metalness,
    roughness: core.roughness,
    clearcoat: core.clearcoat,
  };
}

/** Build normalized spherical-product 3D Gielis superformula BufferGeometry. */
export function createSupershapeGeometry(
  params: SuperformulaParams,
  resolution = 144,
): THREE.BufferGeometry {
  const { p1, p2, twist, rippleFreq, rippleAmp } = params;
  const stride = resolution + 1;
  const vertCount = stride * stride;
  const vertices = new Float32Array(vertCount * 3);
  const uvs = new Float32Array(vertCount * 2);
  const indices = new Uint32Array(resolution * resolution * 6);

  // Longitude and ripple are independent of latitude. Rotate each row by its twist.
  const longitudeX = new Float64Array(stride);
  const longitudeY = new Float64Array(stride);
  for (let j = 0; j <= resolution; j++) {
    const theta = -Math.PI + (j / resolution) * Math.PI * 2;
    const r1 = superformula(theta, p1.m, p1.n1, p1.n2, p1.n3);
    const r = rippleAmp > 0 ? r1 * (1 + rippleAmp * Math.sin(rippleFreq * theta)) : r1;
    longitudeX[j] = r * Math.cos(theta);
    longitudeY[j] = r * Math.sin(theta);
  }

  let vOff = 0;
  let uvOff = 0;
  for (let i = 0; i <= resolution; i++) {
    const v = i / resolution;
    const phi = -Math.PI / 2 + v * Math.PI;
    const r2 = superformula(phi, p2.m, p2.n1, p2.n2, p2.n3);
    const xy = r2 * Math.cos(phi);
    const z = r2 * Math.sin(phi);
    const cosTwist = xy * Math.cos(phi * twist);
    const sinTwist = xy * Math.sin(phi * twist);

    for (let j = 0; j <= resolution; j++) {
      const x = longitudeX[j]!;
      const y = longitudeY[j]!;
      vertices[vOff++] = x * cosTwist - y * sinTwist;
      vertices[vOff++] = x * sinTwist + y * cosTwist;
      vertices[vOff++] = z;
      uvs[uvOff++] = j / resolution;
      uvs[uvOff++] = v;
    }
  }

  let iOff = 0;
  for (let i = 0; i < resolution; i++) {
    for (let j = 0; j < resolution; j++) {
      const a = i * stride + j;
      const b = a + stride;
      const c = a + 1;
      const d = b + 1;
      indices[iOff++] = a;
      indices[iOff++] = c;
      indices[iOff++] = b;
      indices[iOff++] = b;
      indices[iOff++] = c;
      indices[iOff++] = d;
    }
  }

  const geometry = new THREE.BufferGeometry();
  geometry.setAttribute('position', new THREE.BufferAttribute(vertices, 3));
  geometry.setAttribute('uv', new THREE.BufferAttribute(uvs, 2));
  geometry.setIndex(new THREE.BufferAttribute(indices, 1));
  geometry.computeVertexNormals();
  geometry.center();
  geometry.computeBoundingSphere();
  const radius = geometry.boundingSphere?.radius || 1;
  const scale = 1.65 / radius;
  geometry.scale(scale, scale, scale);
  return geometry;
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
  pmremGenerator: THREE.PMREMGenerator,
  seed: number,
  style: SuperformulaStyle,
  stripColors: readonly number[],
): THREE.WebGLRenderTarget {
  const rng = createPRNG(seed ^ 0x9e3779b9);

  const envScene = new THREE.Scene();
  envScene.background = new THREE.Color(style === 'glass' ? 0x000000 : 0x0d0f14);

  const palette: readonly number[] =
    style === 'glass' ? [0xffffff, 0xffffff, 0x00f0ff, 0xff2a55, 0x00ff66, 0x3b82f6] : stripColors;

  const stripGeo = new THREE.PlaneGeometry(11, 2.4);
  const stripMats: THREE.MeshBasicMaterial[] = [];
  for (let i = 0; i < 10; i++) {
    const hex = palette[i % palette.length] ?? 0xffffff;
    const intensity = style === 'glass' ? randRange(rng, 3.6, 4.5) : randRange(rng, 3.0, 4.2);
    const mat = new THREE.MeshBasicMaterial({
      color: new THREE.Color(hex).multiplyScalar(intensity),
      side: THREE.DoubleSide,
    });
    stripMats.push(mat);
    const strip = new THREE.Mesh(stripGeo, mat);
    const angle = (i / 10) * Math.PI * 2 + randRange(rng, -0.25, 0.25);
    strip.position.set(Math.cos(angle) * 8.5, randRange(rng, -5.8, 5.8), Math.sin(angle) * 8.5);
    strip.lookAt(0, 0, 0);
    envScene.add(strip);
  }

  try {
    return pmremGenerator.fromScene(envScene, 0.02);
  } finally {
    stripGeo.dispose();
    for (const m of stripMats) m.dispose();
  }
}

const AVATAR_SIZE = 256;

/** One rig per worker. The queue serializes access to both canvases. */
export function createAvatarRenderer() {
  const canvas = new OffscreenCanvas(AVATAR_SIZE * 2, AVATAR_SIZE * 2);
  const thumbnail = new OffscreenCanvas(AVATAR_SIZE, AVATAR_SIZE);
  const ctx = thumbnail.getContext('2d');
  if (!ctx) throw new Error('Avatar thumbnail canvas unavailable');
  const renderer = new THREE.WebGLRenderer({ canvas, antialias: true, alpha: false });
  renderer.toneMapping = THREE.ACESFilmicToneMapping;
  renderer.toneMappingExposure = 1.22;

  const scene = new THREE.Scene();
  const camera = new THREE.PerspectiveCamera(40, 1, 0.1, 100);
  camera.position.set(0, 0.25, 5.15);
  camera.lookAt(0, 0, 0);
  const keyLight = new THREE.DirectionalLight(0xffffff, 1.15);
  keyLight.position.set(4, 6, 5);
  scene.add(keyLight);
  const pmrem = new THREE.PMREMGenerator(renderer);
  const bumpMap = createMicroGrainBumpMap();

  return function render(seed: number): Promise<Blob> {
    const params = deriveSuperformulaParams(seed);
    const metallicPalette = resolveMetallicPalette(seed);
    const envRT = createStudioEnvMap(pmrem, seed, params.effectiveStyle, metallicPalette.strips);
    scene.background = new THREE.Color(params.effectiveStyle === 'glass' ? 0x000000 : 0xffffff);
    scene.environment = envRT.texture;
    const geometry = createSupershapeGeometry(params, 96);
    const material =
      params.effectiveStyle === 'glass'
        ? new THREE.MeshPhysicalMaterial({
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
          })
        : new THREE.MeshPhysicalMaterial({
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

    const mesh = new THREE.Mesh(geometry, material);
    mesh.rotation.set(...deriveAvatarRotation(seed));
    scene.add(mesh);
    try {
      renderer.render(scene, camera);
      if (renderer.getContext().isContextLost()) throw new Error('Avatar context lost');
      ctx.drawImage(canvas, 0, 0, AVATAR_SIZE, AVATAR_SIZE);
      return thumbnail.convertToBlob({ type: 'image/webp', quality: 0.88 });
    } finally {
      scene.remove(mesh);
      scene.environment = null;
      geometry.dispose();
      material.dispose();
      envRT.dispose();
    }
  };
}
