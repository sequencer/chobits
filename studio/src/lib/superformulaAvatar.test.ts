import { describe, expect, it } from 'vitest';
import {
  avatarSeed,
  createPRNG,
  deriveAvatarRotation,
  deriveSuperformulaParams,
  getAvatarSvgDataUri,
  stringToSeed,
  superformula,
} from './superformulaAvatarCore';
import { createSupershapeGeometry, resolveMetallicPalette } from './superformulaAvatar';

const TEST_SEEDS = [
  'alice@laptop',
  'alice1@laptop',
  'bob@laptop',
  'carol@idc',
  'dave@eu-gpu',
  'codex-5.3@laptop',
  'claude-opus@idc',
  'gemini-pro@eu-gpu',
  'qwen-coder@laptop',
  'satoshi.eth',
  'designer_042',
  'johan.gielis@rhino.art',
  '0x71C7656EC7ab88b098defB751B7401B5f6d8976F',
  'sakura_design_2026',
  'studio.prism.tokyo',
  'quantum_lotus_99',
  'axiom-verif@idc',
  'opendal-blob-gc@tokyo-lab',
  'hop-guard-42@eu-gpu',
  'root@cluster-0',
  'kernel-patch-bot@idc',
  'spiffe://chobits.local/site/laptop',
  'spiffe://chobits.local/site/eu-gpu',
  'user-uuid-0001',
  'user-uuid-0002',
  'hardware-rtl-ci@laptop',
  'security-audit@idc',
  'federation-relay@tokyo-lab',
  'anonymous-guest-1',
  'anonymous-guest-2',
  'anonymous-guest-3',
  'anonymous-guest-4',
  'anonymous-guest-5',
  'anonymous-guest-6',
  'anonymous-guest-7',
  'anonymous-guest-8',
  'anonymous-guest-9',
  'anonymous-guest-10',
  'anonymous-guest-11',
  'anonymous-guest-12',
];

describe('superformulaAvatar', () => {
  it('hashes identical seeds deterministically and separates nearby strings', () => {
    const s1 = stringToSeed('alice@laptop');
    const s2 = stringToSeed('alice@laptop');
    const s3 = stringToSeed('alice1@laptop');

    expect(s1).toBe(s2);
    expect(s1).not.toBe(s3);

    const rngA = createPRNG(s1);
    const rngB = createPRNG(s2);
    expect([rngA(), rngA(), rngA()]).toEqual([rngB(), rngB(), rngB()]);
  });

  it('randomizes style, archetypes, and palettes purely from identity seed with zero options', () => {
    const styles = new Set<string>();
    const archetypes = new Set<string>();
    const paletteKeys = new Set<string>();

    for (const id of TEST_SEEDS) {
      const seed = stringToSeed(id);
      const params = deriveSuperformulaParams(seed);
      const palette = resolveMetallicPalette(seed);
      const rotA = deriveAvatarRotation(seed);
      const rotB = deriveAvatarRotation(seed);

      expect(params.p1.m).toBeGreaterThanOrEqual(3);
      expect(params.p2.m).toBeGreaterThanOrEqual(4);
      expect(rotA).toEqual(rotB);
      expect(palette.iridescenceRange[0]).toBeLessThan(palette.iridescenceRange[1]);

      styles.add(params.effectiveStyle);
      archetypes.add(params.archetypeName);
      paletteKeys.add(palette.key);
    }

    expect(styles.has('metal')).toBe(true);
    expect(styles.has('glass')).toBe(true);
    expect(archetypes.size).toBe(4);
    expect(paletteKeys.size).toBeGreaterThanOrEqual(5);
  });

  it('computes finite bounded superformula radii and 3D BufferGeometry', () => {
    expect(superformula(0, 0, 1, 1, 1)).toBeGreaterThan(0);

    for (const id of TEST_SEEDS.slice(0, 8)) {
      const params = deriveSuperformulaParams(stringToSeed(id));
      const geo = createSupershapeGeometry(params, 32);
      const pos = geo.getAttribute('position');
      const norm = geo.getAttribute('normal');
      expect(pos.count).toBe(33 * 33);
      expect(norm.count).toBe(pos.count);

      for (let i = 0; i < pos.array.length; i++) {
        expect(Number.isFinite(pos.array[i])).toBe(true);
        expect(Number.isFinite(norm.array[i])).toBe(true);
      }

      geo.computeBoundingSphere();
      expect(geo.boundingSphere).not.toBeNull();
      expect(geo.boundingSphere!.radius).toBeCloseTo(1.65, 2);
      geo.dispose();
    }
  });

  it('preserves the original twisted and rippled surface after factoring out longitude', () => {
    const params = deriveSuperformulaParams(avatarSeed('sample2@example.test'));
    const geometry = createSupershapeGeometry(params, 96);
    const position = geometry.getAttribute('position');
    // Reference vertices from the original per-vertex theta + phi * twist formula.
    expect(position.getX(17 * 97 + 32)).toBeCloseTo(0.652773, 5);
    expect(position.getY(17 * 97 + 32)).toBeCloseTo(0.310571, 5);
    expect(position.getX(79 * 97 + 81)).toBeCloseTo(0.616244, 5);
    expect(position.getY(79 * 97 + 81)).toBeCloseTo(0.486790, 5);
    geometry.dispose();
  });

  it('returns deterministic SVG placeholders for normalized seeds', () => {
    const seed = avatarSeed('alice@laptop');
    expect(avatarSeed(' alice@laptop ')).toBe(seed);
    expect(avatarSeed('   ')).toBe(avatarSeed('anonymous'));
    const uri = getAvatarSvgDataUri(seed);
    expect(uri).toMatch(/^data:image\/svg\+xml/);
    expect(getAvatarSvgDataUri(seed)).toBe(uri);
    expect(getAvatarSvgDataUri(avatarSeed('alice1@laptop'))).not.toBe(uri);
  });
});
