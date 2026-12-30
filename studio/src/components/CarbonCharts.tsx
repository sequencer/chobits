import { lazy, Suspense, type ComponentType } from 'react';

export interface ChartDatum {
  group: string;
  key?: string;
  value: number;
}

export interface CarbonQuotaMeterProps {
  label: string;
  percent: number;
  status?: 'success' | 'warning' | 'danger';
  height?: string;
}

export interface CarbonDonutBreakdownProps {
  title?: string;
  centerLabel?: string;
  data: { group: string; value: number }[];
  height?: string;
}

export interface CarbonTreemapDatum {
  name: string;
  value: number;
  group?: string;
  label?: string;
  detail?: string;
}

export interface CarbonTreemapProps {
  data: CarbonTreemapDatum[];
  height?: string;
}

export interface CarbonSimpleBarChartProps {
  formatValue?: (value: number) => string;
  title?: string;
  data: { group: string; key: string; value: number }[];
  height?: string;
  horizontal?: boolean;
}

export interface CarbonStackedBarChartProps {
  title?: string;
  data: { group: string; key: string; value: number }[];
  height?: string;
  horizontal?: boolean;
}

const LazyQuotaMeter = lazy(() =>
  import('./CarbonChartsImpl').then((m) => ({ default: m.CarbonQuotaMeterImpl })),
);
const LazyDonutBreakdown = lazy(() =>
  import('./CarbonChartsImpl').then((m) => ({ default: m.CarbonDonutBreakdownImpl })),
);
const LazyTreemap = lazy(() =>
  import('./CarbonChartsImpl').then((m) => ({ default: m.CarbonTreemapImpl })),
);
const LazySimpleBarChart = lazy(() =>
  import('./CarbonChartsImpl').then((m) => ({ default: m.CarbonSimpleBarChartImpl })),
);
const LazyStackedBarChart = lazy(() =>
  import('./CarbonChartsImpl').then((m) => ({ default: m.CarbonStackedBarChartImpl })),
);

function renderLazyChart<P extends { height?: string }>(
  LazyComp: ComponentType<P>,
  props: P,
  defaultHeight: string,
) {
  const h = props.height ?? defaultHeight;
  if (typeof window === 'undefined') {
    return <div className="cds--chart-holder chart-holder cb-chart-placeholder" style={{ height: h }} />;
  }
  return (
    <Suspense fallback={<div className="cb-chart-placeholder" style={{ height: h }} />}>
      <LazyComp {...props} />
    </Suspense>
  );
}

export function CarbonQuotaMeter(props: CarbonQuotaMeterProps) {
  return renderLazyChart(LazyQuotaMeter, props, '48px');
}

export function CarbonDonutBreakdown(props: CarbonDonutBreakdownProps) {
  if (!props.data.some((d) => Number.isFinite(d.value) && d.value > 0)) return null;
  return renderLazyChart(LazyDonutBreakdown, props, '210px');
}

export function CarbonTreemap(props: CarbonTreemapProps) {
  if (!props.data.some((d) => Number.isFinite(d.value) && d.value > 0)) return null;
  return renderLazyChart(LazyTreemap, props, '132px');
}

export function CarbonSimpleBarChart(props: CarbonSimpleBarChartProps) {
  if (props.data.length === 0) return null;
  return renderLazyChart(LazySimpleBarChart, props, '180px');
}

export function CarbonStackedBarChart(props: CarbonStackedBarChartProps) {
  if (props.data.length === 0) return null;
  return renderLazyChart(LazyStackedBarChart, props, '190px');
}
