import { useMemo } from 'react';
import {
  ChartTheme,
  DonutChart,
  MeterChart,
  SimpleBarChart,
  StackedBarChart,
  ScaleTypes,
  type BarChartOptions,
  type DonutChartOptions,
  type MeterChartOptions,
  type StackedBarChartOptions,
} from '@carbon/charts-react';
import { useStudio } from '../api/studioContext';

export interface ChartDatum {
  group: string;
  key?: string;
  value: number;
}

function useCarbonChartTheme(): ChartTheme {
  const { theme } = useStudio();
  return theme === 'dark' ? ChartTheme.G100 : ChartTheme.WHITE;
}

export interface CarbonQuotaMeterProps {
  label: string;
  percent: number;
  status?: 'success' | 'warning' | 'danger';
  height?: string;
}

export function CarbonQuotaMeter({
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
        status: {
          ranges:
            status === 'danger'
              ? [{ range: [0, 100], status: 'danger' as never }]
              : status === 'warning'
                ? [{ range: [0, 100], status: 'warning' as never }]
                : [{ range: [0, 100], status: 'success' as never }],
        },
      },
    }),
    [chartTheme, height, status],
  );

  return <MeterChart data={data} options={options} />;
}

export interface CarbonProportionalMeterProps {
  segments: { group: string; value: number }[];
  total: number;
  unit?: string;
  height?: string;
}

export function CarbonProportionalMeter({
  segments,
  total,
  unit = 'tok',
  height,
}: CarbonProportionalMeterProps) {
  const chartTheme = useCarbonChartTheme();
  const safeSegments = useMemo(
    () => segments.filter((seg) => Number.isFinite(seg.value) && seg.value > 0),
    [segments],
  );
  const resolvedHeight =
    height ??
    (safeSegments.length > 5
      ? '118px'
      : safeSegments.length > 3
        ? '96px'
        : '76px');
  const safeTotal = Math.max(
    1,
    total,
    safeSegments.reduce((acc, s) => acc + s.value, 0),
  );

  const options = useMemo<MeterChartOptions>(
    () => ({
      theme: chartTheme,
      height: resolvedHeight,
      toolbar: { enabled: false },
      legend: { enabled: true },
      meter: {
        showLabels: false,
        proportional: {
          total: safeTotal,
          unit,
        },
      },
    }),
    [chartTheme, resolvedHeight, safeTotal, unit],
  );

  if (safeSegments.length === 0) return null;
  return <MeterChart data={safeSegments} options={options} />;
}

export interface CarbonDonutBreakdownProps {
  title?: string;
  centerLabel?: string;
  data: { group: string; value: number }[];
  height?: string;
}

export function CarbonDonutBreakdown({
  title,
  centerLabel,
  data,
  height = '210px',
}: CarbonDonutBreakdownProps) {
  const chartTheme = useCarbonChartTheme();
  const nonEmpty = useMemo(
    () => data.filter((d) => Number.isFinite(d.value) && d.value > 0),
    [data],
  );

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

export interface CarbonSimpleBarChartProps {
  title?: string;
  data: { group: string; key: string; value: number }[];
  height?: string;
  horizontal?: boolean;
}

export function CarbonSimpleBarChart({
  title,
  data,
  height = '180px',
  horizontal = false,
}: CarbonSimpleBarChartProps) {
  const chartTheme = useCarbonChartTheme();

  const valueAxis = useMemo(() => {
    const allIntegers = data.every((d) => Number.isInteger(d.value));
    const maxVal = data.reduce((m, d) => Math.max(m, d.value), 0);
    if (allIntegers && maxVal > 0 && maxVal <= 6) {
      const explicitTicks = Array.from({ length: maxVal + 1 }, (_, i) => i);
      return { mapsTo: 'value', domain: [0, maxVal] as [number, number], ticks: { values: explicitTicks } };
    }
    return { mapsTo: 'value' };
  }, [data]);

  const options = useMemo<BarChartOptions>(
    () => ({
      title,
      theme: chartTheme,
      resizable: true,
      height,
      toolbar: { enabled: false },
      legend: { enabled: false },
      axes: horizontal
        ? {
            left: { mapsTo: 'key', scaleType: ScaleTypes.LABELS },
            bottom: valueAxis,
          }
        : {
            bottom: { mapsTo: 'key', scaleType: ScaleTypes.LABELS },
            left: valueAxis,
          },
    }),
    [chartTheme, height, horizontal, title, valueAxis],
  );

  if (data.length === 0) return null;
  return <SimpleBarChart data={data} options={options} />;
}

export interface CarbonStackedBarChartProps {
  title?: string;
  data: { group: string; key: string; value: number }[];
  height?: string;
  horizontal?: boolean;
}

export function CarbonStackedBarChart({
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
        ? {
            left: { mapsTo: 'key', scaleType: ScaleTypes.LABELS },
            bottom: { mapsTo: 'value', stacked: true },
          }
        : {
            bottom: { mapsTo: 'key', scaleType: ScaleTypes.LABELS },
            left: { mapsTo: 'value', stacked: true },
          },
    }),
    [chartTheme, height, horizontal, title],
  );

  if (data.length === 0) return null;
  return <StackedBarChart data={data} options={options} />;
}
