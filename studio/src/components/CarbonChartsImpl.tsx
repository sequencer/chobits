import '@carbon/charts-react/styles.css';
import treemapColors from './treemap.module.scss';
import { useEffect, useMemo, useRef } from 'react';
import {
  ChartTheme,
  DonutChart as RawDonutChart,
  MeterChart as RawMeterChart,
  SimpleBarChart as RawSimpleBarChart,
  StackedBarChart as RawStackedBarChart,
  TreemapChart as RawTreemapChart,
  type TreemapChartOptions,
  ScaleTypes,
  type BarChartOptions,
  type DonutChartOptions,
  type MeterChartOptions,
  type StackedBarChartOptions,
} from '@carbon/charts-react';

/**
 * `@carbon/charts-react` BaseChart omits `componentWillUnmount`, and
 * `@carbon/charts` DOMUtils attaches an anonymous `document` `fullscreenchange`
 * listener per chart instance that is never removed—leaking every unmounted
 * chart's SVG subtree, ResizeObserver, and d3 model forever.
 * Subclassing fixes unmount cleanup while keeping full chart & fullscreen behavior.
 */
interface CarbonBaseChartInstance {
  chart?: { destroy?: () => void };
  createChart(el: HTMLDivElement, data: unknown, options: unknown): unknown;
  componentWillUnmount?(): void;
}

// Subclassing React class components requires a generic constructor signature over unknown[].
function withChartCleanup<T extends abstract new (...args: never[]) => CarbonBaseChartInstance>(Base: T): T {
  const Ctor = Base as unknown as new (...args: unknown[]) => CarbonBaseChartInstance;
  class ManagedCarbonChart extends Ctor {
    private _fsListeners: EventListenerOrEventListenerObject[] = [];

    override createChart(el: HTMLDivElement, data: unknown, options: unknown): unknown {
      if (typeof document === 'undefined') return super.createChart(el, data, options);
      const captured = this._fsListeners;
      const origAdd = document.addEventListener;
      document.addEventListener = function (
        this: Document,
        type: string,
        listener: EventListenerOrEventListenerObject | null,
        opts?: boolean | AddEventListenerOptions,
      ) {
        if (type === 'fullscreenchange' && listener) captured.push(listener);
        if (listener) origAdd.call(this, type, listener, opts);
      } as typeof document.addEventListener;
      try {
        // Carbon removes its holder on destroy. Keep React's node intact for
        // Strict Mode remounts and for unmounting a chart as live data changes.
        const holder = el.appendChild(document.createElement('div'));
        return super.createChart(holder, data, options);
      } finally {
        document.addEventListener = origAdd;
      }
    }

    override componentWillUnmount(): void {
      if (typeof document !== 'undefined') {
        for (const listener of this._fsListeners) {
          document.removeEventListener('fullscreenchange', listener);
        }
      }
      this._fsListeners.length = 0;
      try {
        this.chart?.destroy?.();
      } catch {
        /* ignore teardown errors on partially initialized charts */
      }
      this.chart = undefined;
      super.componentWillUnmount?.();
    }
  }
  return ManagedCarbonChart as unknown as T;
}

const MeterChart = withChartCleanup(RawMeterChart);
const DonutChart = withChartCleanup(RawDonutChart);
const TreemapChart = withChartCleanup(RawTreemapChart);
const SimpleBarChart = withChartCleanup(RawSimpleBarChart);
const StackedBarChart = withChartCleanup(RawStackedBarChart);
import { useStudioSelector } from '../api/studioContext';
import type {
  CarbonDonutBreakdownProps,
  CarbonQuotaMeterProps,
  CarbonSimpleBarChartProps,
  CarbonTreemapProps,
  CarbonStackedBarChartProps,
} from './CarbonCharts';

function useCarbonChartTheme(): ChartTheme {
  const theme = useStudioSelector((s) => s.theme);
  return theme === 'dark' ? ChartTheme.G100 : ChartTheme.WHITE;
}

export function CarbonQuotaMeterImpl({
  label,
  percent,
  status = 'success',
  height = '48px',
}: CarbonQuotaMeterProps) {
  const chartTheme = useCarbonChartTheme();
  const clamped = Math.max(0, Math.min(100, Math.round(percent)));
  const data = useMemo(() => [{ group: label, value: clamped }], [label, clamped]);
  const options = useMemo<MeterChartOptions>(
    () => ({
      theme: chartTheme,
      height,
      toolbar: { enabled: false },
      legend: { enabled: false },
      meter: {
        showLabels: false,
        status: { ranges: [{ range: [0, 100], status: status as never }] },
      },
    }),
    [chartTheme, height, status],
  );
  return <MeterChart data={data} options={options} />;
}

export function CarbonDonutBreakdownImpl({
  title,
  centerLabel,
  data,
  height = '210px',
}: CarbonDonutBreakdownProps) {
  const chartTheme = useCarbonChartTheme();
  const nonEmpty = useMemo(() => data.filter((d) => Number.isFinite(d.value) && d.value > 0), [data]);
  const options = useMemo<DonutChartOptions>(
    () => ({
      title,
      theme: chartTheme,
      resizable: true,
      height,
      toolbar: { enabled: false },
      legend: { alignment: 'center' as never },
      donut: {
        alignment: 'center' as never,
        center: centerLabel ? { label: centerLabel } : undefined,
      },
    }),
    [centerLabel, chartTheme, height, title],
  );
  if (nonEmpty.length === 0) return null;
  return <DonutChart data={nonEmpty} options={options} />;
}

function useChartResize(ref: React.RefObject<RawTreemapChart | RawSimpleBarChart | null>) {
  // Carbon's internal observer stays attached after destroy. Disconnect ours
  // when switching runs and ignore height changes caused by the chart itself.
  useEffect(() => {
    const element = ref.current?.chartRef.current;
    if (!element || typeof ResizeObserver === 'undefined') return;
    let width = element.clientWidth;
    const observer = new ResizeObserver(() => {
      if (width === element.clientWidth) return;
      width = element.clientWidth;
      ref.current?.chart?.update(false);
    });
    // A dropdown can mount the chart during a resize notification.
    const frame = requestAnimationFrame(() => observer.observe(element));
    return () => {
      cancelAnimationFrame(frame);
      observer.disconnect();
    };
  }, [ref]);
}

const treemapHues = ['teal', 'blue', 'purple', 'red', 'green', 'neutral'];

export function CarbonTreemapImpl({ data, height = '132px' }: CarbonTreemapProps) {
  const chartTheme = useCarbonChartTheme();
  const ref = useRef<RawTreemapChart>(null);
  useChartResize(ref);
  const groups = useMemo(() => data.map((d) => ({
    name: d.group ?? d.name,
    children: [{
      name: d.name,
      label: d.label ?? d.name,
      value: d.value,
      detail: d.detail,
      showLabel: true,
    }],
  })), [data]);
  const byGroup = useMemo(() => new Map(data.map((d) => [d.group ?? d.name, d])), [data]);
  const options = useMemo<TreemapChartOptions>(() => ({
    color: {
      scale: Object.fromEntries(groups.map(({ name }, index) => {
        const hue = treemapHues[index % treemapHues.length];
        const theme = chartTheme === ChartTheme.G100 ? 'dark' : 'light';
        return [name, treemapColors[`${theme}-${hue}`]];
      })),
    },
    theme: chartTheme,
    height,
    resizable: false,
    animations: false,
    toolbar: { enabled: false },
    legend: { enabled: false },
    tooltip: {
      enabled: true,
      customHTML: (items, fallback) => {
        const first = Array.isArray(items) ? (items[0] as { label?: unknown } | undefined) : undefined;
        const entry = typeof first?.label === 'string' ? byGroup.get(first.label) : undefined;
        if (!entry) return fallback;
        const label = document.createElement('span');
        label.textContent = [entry.label ?? entry.name, entry.detail].filter(Boolean).join(' · ');
        return label.innerHTML;
      },
    },
  }), [byGroup, chartTheme, groups, height]);
  return <TreemapChart ref={ref} data={groups} options={options} />;
}

export function CarbonSimpleBarChartImpl({
  title,
  data,
  formatValue,
  height = '180px',
  horizontal = false,
}: CarbonSimpleBarChartProps) {
  const chartTheme = useCarbonChartTheme();
  const ref = useRef<RawSimpleBarChart>(null);
  useChartResize(ref);
  const options = useMemo<BarChartOptions>(() => {
    const max = data.reduce((m, d) => Math.max(m, d.value), 0);
    const smallIntegers = max > 0 && max <= 6 && data.every((d) => Number.isInteger(d.value));
    const values = smallIntegers && !formatValue ? Array.from({ length: max + 1 }, (_, i) => i) : undefined;
    const valueAxis = {
      mapsTo: 'value',
      domain: values ? [0, max] : undefined,
      ticks: {
        values,
        number: horizontal ? 3 : undefined,
        formatter: formatValue ? (tick: number | Date) => formatValue(Number(tick)) : undefined,
      },
    };
    const labels = { mapsTo: 'key', scaleType: ScaleTypes.LABELS };
    return {
      title,
      theme: chartTheme,
      resizable: false,
      height,
      toolbar: { enabled: false },
      legend: { enabled: false },
      tooltip: {
        customHTML: (_, fallback, datum) => {
          if (typeof datum?.value !== 'number' || !datum.key) return fallback;
          const label = document.createElement('span');
          label.textContent = `${datum.key} · ${formatValue ? formatValue(datum.value) : datum.value}`;
          return label.innerHTML;
        },
      },
      grid: horizontal ? { x: { numberOfTicks: values ? max : 3 }, y: { enabled: false } } : undefined,
      axes: horizontal ? { left: labels, bottom: valueAxis } : { bottom: labels, left: valueAxis },
    };
  }, [chartTheme, data, formatValue, height, horizontal, title]);
  if (data.length === 0) return null;
  return <SimpleBarChart ref={ref} data={data} options={options} />;
}

export function CarbonStackedBarChartImpl({
  title,
  data,
  height = '190px',
  horizontal = false,
}: CarbonStackedBarChartProps) {
  const chartTheme = useCarbonChartTheme();
  const options = useMemo<StackedBarChartOptions>(
    () => ({
      title,
      theme: chartTheme,
      resizable: true,
      height,
      toolbar: { enabled: false },
      axes: horizontal
        ? { left: { mapsTo: 'key', scaleType: ScaleTypes.LABELS }, bottom: { mapsTo: 'value', stacked: true } }
        : { bottom: { mapsTo: 'key', scaleType: ScaleTypes.LABELS }, left: { mapsTo: 'value', stacked: true } },
    }),
    [chartTheme, height, horizontal, title],
  );
  if (data.length === 0) return null;
  return <StackedBarChart data={data} options={options} />;
}
