import { useEffect, useRef, useState, type JSX, type RefObject } from 'react';

export type PromoSvgDiagramId = 'federation';

export type PromoDiagramId =
  | 'workspace'
  | 'collab'
  | 'previews'
  | 'pool'
  | 'gate'
  | PromoSvgDiagramId;

function useDiagramActive(svgRef: RefObject<SVGSVGElement | null>): boolean {
  const [active, setActive] = useState(true);

  useEffect(() => {
    if (typeof window === 'undefined') return undefined;
    let inView = typeof IntersectionObserver === 'undefined';

    const sync = () => {
      const visible = typeof document === 'undefined' || !document.hidden;
      setActive(inView && visible);
    };

    let obs: IntersectionObserver | null = null;
    if (svgRef.current && typeof IntersectionObserver !== 'undefined') {
      obs = new IntersectionObserver(
        (entries) => {
          inView = entries.some((e) => e.isIntersecting);
          sync();
        },
        { threshold: 0.05 },
      );
      obs.observe(svgRef.current);
    }

    if (typeof document !== 'undefined') {
      document.addEventListener('visibilitychange', sync);
    }
    sync();

    return () => {
      obs?.disconnect();
      if (typeof document !== 'undefined') {
        document.removeEventListener('visibilitychange', sync);
      }
    };
  }, [svgRef]);

  return active;
}

function GridPattern({ id, size = 20 }: { id: string; size?: number }): JSX.Element {
  return (
    <defs>
      <pattern id={id} width={size} height={size} patternUnits="userSpaceOnUse">
        <path
          d={`M ${size} 0 L 0 0 0 ${size}`}
          fill="none"
          className="cb-diag-grid-line"
        />
      </pattern>
    </defs>
  );
}

function Crosshair({ x, y, r = 5 }: { x: number; y: number; r?: number }): JSX.Element {
  return (
    <g className="cb-diag-crosshair" aria-hidden="true">
      <line x1={x - r} y1={y} x2={x + r} y2={y} />
      <line x1={x} y1={y - r} x2={x} y2={y + r} />
    </g>
  );
}

export function HeroPosterDiagram(): JSX.Element {
  const svgRef = useRef<SVGSVGElement | null>(null);
  const active = useDiagramActive(svgRef);

  return (
    <svg
      ref={svgRef}
      className={`cb-diagram-svg cb-diagram-hero${active ? '' : ' is-paused'}`}
      viewBox="0 0 480 440"
      role="img"
      aria-hidden="true"
    >
      <GridPattern id="cb-grid-hero" size={20} />
      <rect x="0" y="0" width="480" height="440" fill="url(#cb-grid-hero)" />

      {/* Registration border & outer ticks */}
      <rect x="20" y="20" width="440" height="400" className="cb-diag-frame" />
      <Crosshair x={20} y={20} r={6} />
      <Crosshair x={460} y={20} r={6} />
      <Crosshair x={20} y={420} r={6} />
      <Crosshair x={460} y={420} r={6} />
      <Crosshair x={240} y={220} r={8} />

      {/* Coordinate ticks */}
      <text x="28" y="36" className="cb-diag-label">00.0</text>
      <text x="412" y="36" className="cb-diag-label">X:440</text>
      <text x="28" y="410" className="cb-diag-label">Y:400</text>
      <text x="380" y="410" className="cb-diag-label">CHOBITS/V2</text>

      {/* Concentric quarter-arcs (IBM poster geometry) */}
      <path d="M 240 60 A 160 160 0 0 1 400 220" className="cb-diag-stroke-subtle" fill="none" />
      <path d="M 240 100 A 120 120 0 0 1 360 220" className="cb-diag-stroke-subtle" fill="none" />
      <path d="M 240 380 A 160 160 0 0 1 80 220" className="cb-diag-stroke-subtle" fill="none" />
      <path d="M 240 340 A 120 120 0 0 1 120 220" className="cb-diag-stroke-subtle" fill="none" />

      {/* Orthogonal 3-harness input bus (left) */}
      <line x1="60" y1="120" x2="140" y2="120" className="cb-diag-stroke-strong" />
      <line x1="60" y1="220" x2="140" y2="220" className="cb-diag-stroke-strong" />
      <line x1="60" y1="320" x2="140" y2="320" className="cb-diag-stroke-strong" />
      <line x1="140" y1="120" x2="140" y2="320" className="cb-diag-stroke-strong" />
      <line x1="140" y1="220" x2="206" y2="220" className="cb-diag-stroke-strong" />

      {/* GPU-composited orthogonal pulse packets into gate */}
      <rect x="-7" y="-2" width="14" height="4" rx="2" className="cb-diag-pulse cb-diag-pulse--a" />
      <rect x="-7" y="-2" width="14" height="4" rx="2" className="cb-diag-pulse cb-diag-pulse--b" />
      <rect x="-7" y="-2" width="14" height="4" rx="2" className="cb-diag-pulse cb-diag-pulse--c" />

      {/* Left harness terminal blocks */}
      <rect x="44" y="108" width="24" height="24" className="cb-diag-fill-layer" />
      <rect x="44" y="208" width="24" height="24" className="cb-diag-fill-layer" />
      <rect x="44" y="308" width="24" height="24" className="cb-diag-fill-layer" />
      <circle cx="56" cy="120" r="3" className="cb-diag-dot-accent" />
      <circle cx="56" cy="220" r="3" className="cb-diag-dot-teal" />
      <circle cx="56" cy="320" r="3" className="cb-diag-dot-purple" />

      <text x="44" y="98" className="cb-diag-label">CODEX</text>
      <text x="44" y="198" className="cb-diag-label">CLAUDE</text>
      <text x="44" y="298" className="cb-diag-label">OMP / AGY</text>

      {/* Vertical boundary axis */}
      <line x1="240" y1="44" x2="240" y2="176" className="cb-diag-axis-dashed" />
      <line x1="240" y1="264" x2="240" y2="396" className="cb-diag-axis-dashed" />
      <text x="248" y="68" className="cb-diag-label">GATE / BOUNDARY</text>

      {/* Central diamond gate node */}
      <g className="cb-diag-hero-gate">
        <rect x="214" y="194" width="52" height="52" className="cb-diag-gate-diamond" />
        <rect x="228" y="208" width="24" height="24" className="cb-diag-gate-core" />
      </g>

      {/* Output bus to paired site modules (right) */}
      <line x1="274" y1="220" x2="320" y2="220" className="cb-diag-stroke-strong" />
      <line x1="320" y1="140" x2="320" y2="300" className="cb-diag-stroke-strong" />
      <line x1="320" y1="140" x2="360" y2="140" className="cb-diag-stroke-strong" />
      <line x1="320" y1="300" x2="360" y2="300" className="cb-diag-stroke-strong" />

      <rect x="-7" y="-2" width="14" height="4" rx="2" className="cb-diag-pulse cb-diag-pulse--out-a" />
      <rect x="-7" y="-2" width="14" height="4" rx="2" className="cb-diag-pulse cb-diag-pulse--out-b" />

      {/* Paired site modules */}
      <g>
        <rect x="360" y="100" width="76" height="80" className="cb-diag-node-box" />
        <rect x="360" y="100" width="76" height="16" className="cb-diag-bar-accent" />
        <text x="368" y="112" className="cb-diag-label-inv">SITE A</text>
        <rect x="372" y="128" width="52" height="14" className="cb-diag-fill-sub" />
        <rect x="372" y="150" width="32" height="14" className="cb-diag-bar-teal" />
      </g>

      <g>
        <rect x="360" y="260" width="76" height="80" className="cb-diag-node-box" />
        <rect x="360" y="260" width="76" height="16" className="cb-diag-bar-strong" />
        <text x="368" y="272" className="cb-diag-label-inv">SITE B</text>
        <rect x="372" y="288" width="52" height="14" className="cb-diag-fill-sub" />
        <rect x="372" y="310" width="44" height="14" className="cb-diag-bar-purple" />
      </g>

      {/* Bottom geometric scale bar */}
      <line x1="160" y1="380" x2="320" y2="380" className="cb-diag-stroke-subtle" />
      <line x1="160" y1="374" x2="160" y2="386" className="cb-diag-stroke-strong" />
      <line x1="200" y1="376" x2="200" y2="384" className="cb-diag-stroke-subtle" />
      <line x1="240" y1="372" x2="240" y2="388" className="cb-diag-stroke-strong" />
      <line x1="280" y1="376" x2="280" y2="384" className="cb-diag-stroke-subtle" />
      <line x1="320" y1="374" x2="320" y2="386" className="cb-diag-stroke-strong" />
    </svg>
  );
}

function FederationDiagram(): JSX.Element {
  const svgRef = useRef<SVGSVGElement | null>(null);
  const active = useDiagramActive(svgRef);

  return (
    <svg
      ref={svgRef}
      className={`cb-diagram-svg${active ? '' : ' is-paused'}`}
      viewBox="0 0 560 220"
      role="img"
      aria-hidden="true"
    >
      <GridPattern id="cb-grid-federation" size={20} />
      <rect x="0" y="0" width="560" height="220" fill="url(#cb-grid-federation)" />

      {/* mTLS peer edges */}
      <path d="M 150 110 H 220" className="cb-diag-stroke-strong" fill="none" />
      <path d="M 340 110 H 410" className="cb-diag-stroke-strong" fill="none" />
      <path d="M 90 60 V 30 H 470 V 60" className="cb-diag-stroke-subtle" fill="none" />

      {/* GPU-composited bidirectional envelope packets */}
      <rect x="-7" y="-2" width="14" height="4" rx="2" className="cb-diag-pulse cb-diag-pulse--short" />
      <rect x="-7" y="-2" width="14" height="4" rx="2" className="cb-diag-pulse cb-diag-pulse--short-rev" />
      <rect x="-8" y="-2" width="16" height="4" rx="2" className="cb-diag-pulse cb-diag-pulse--fed-top" />

      <text x="264" y="24" className="cb-diag-label">mTLS</text>
      <text x="170" y="102" className="cb-diag-label">mTLS</text>
      <text x="360" y="102" className="cb-diag-label">mTLS</text>

      {/* Site 1: WORKSTATION */}
      <g>
        <rect x="30" y="60" width="120" height="104" className="cb-diag-node-box" />
        <rect x="30" y="60" width="120" height="20" className="cb-diag-bar-accent" />
        <text x="40" y="74" className="cb-diag-label-inv">WORKSTATION</text>
        <rect x="42" y="94" width="96" height="24" className="cb-diag-fill-sub" />
        <text x="54" y="110" className="cb-diag-label">SQLITE</text>
        <rect x="42" y="126" width="96" height="24" className="cb-diag-fill-sub" />
        <text x="54" y="142" className="cb-diag-label">BLOBS</text>
      </g>

      {/* Site 2: DATACENTER */}
      <g>
        <rect x="220" y="60" width="120" height="104" className="cb-diag-node-box" />
        <rect x="220" y="60" width="120" height="20" className="cb-diag-bar-strong" />
        <text x="234" y="74" className="cb-diag-label-inv">DATACENTER</text>
        <rect x="232" y="94" width="96" height="24" className="cb-diag-fill-sub" />
        <text x="244" y="110" className="cb-diag-label">SQLITE</text>
        <rect x="232" y="126" width="96" height="24" className="cb-diag-fill-sub" />
        <text x="244" y="142" className="cb-diag-label">BLOBS</text>
      </g>

      {/* Site 3: GPU-NODE */}
      <g>
        <rect x="410" y="60" width="120" height="104" className="cb-diag-node-box" />
        <rect x="410" y="60" width="120" height="20" className="cb-diag-bar-teal" />
        <text x="430" y="74" className="cb-diag-label-inv">GPU-NODE</text>
        <rect x="422" y="94" width="96" height="24" className="cb-diag-fill-sub" />
        <text x="434" y="110" className="cb-diag-label">SQLITE</text>
        <rect x="422" y="126" width="96" height="24" className="cb-diag-fill-sub" />
        <text x="434" y="142" className="cb-diag-label">BLOBS</text>
      </g>

      <text x="30" y="190" className="cb-diag-label">LOCAL STATE</text>
      <text x="220" y="190" className="cb-diag-label">LOCAL STATE</text>
      <text x="410" y="190" className="cb-diag-label">LOCAL STATE</text>
    </svg>
  );
}

export function PromoFeatureDiagram({
  id,
}: {
  id: PromoSvgDiagramId;
}): JSX.Element {
  if (id === 'federation') return <FederationDiagram />;
  return <FederationDiagram />;
}
