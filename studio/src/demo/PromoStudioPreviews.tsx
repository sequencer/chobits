import { useEffect, useRef, useState, type JSX, type RefObject } from 'react';
import {
  Button,
  Layer,
  Theme,
  Tile,
  preview__IconIndicator as IconIndicator,
} from '@carbon/react';
import { FastTag as Tag } from '../components/FastCarbon';
import {
  Activity,
  Book,
  Code,
  Document,
  EventSchedule,
  Send,
  SendAlt,
  SettingsAdjust,
} from '@carbon/icons-react';
import { getHarnessLogo } from '../lib/harnessLogo';
import { AvatarImage } from '../components/AvatarImage';
import type { DemoLocale } from './demoMessages';
import { staticPreviewUrl } from './previewPlugins';
import type { PromoCatalog } from './promoMessages';

function usePreviewCycle(
  stepCount: number,
  intervalMs: number,
  initialStep = 0,
  containerRef?: RefObject<HTMLDivElement | null>,
  cycleWithReducedMotion = false,
) {
  const [step, setStep] = useState(initialStep);

  useEffect(() => {
    if (typeof window === 'undefined') return undefined;
    const reduced = !cycleWithReducedMotion ? window.matchMedia?.('(prefers-reduced-motion: reduce)') : undefined;

    let timer: number | null = null;
    let inView = !containerRef || typeof IntersectionObserver === 'undefined';

    const sync = () => {
      const shouldRun = !reduced?.matches && inView && (typeof document === 'undefined' || !document.hidden);
      if (shouldRun && timer === null) {
        timer = window.setInterval(() => {
          setStep((prev) => (prev + 1) % stepCount);
        }, intervalMs);
      } else if (!shouldRun && timer !== null) {
        window.clearInterval(timer);
        timer = null;
      }
    };

    let obs: IntersectionObserver | null = null;
    if (containerRef?.current && typeof IntersectionObserver !== 'undefined') {
      obs = new IntersectionObserver(
        (entries) => {
          inView = entries.some((e) => e.isIntersecting);
          sync();
        },
        { threshold: 0.05 },
      );
      obs.observe(containerRef.current);
    }

    reduced?.addEventListener('change', sync);
    const onVisibility = () => sync();
    if (typeof document !== 'undefined') {
      document.addEventListener('visibilitychange', onVisibility);
    }
    sync();

    return () => {
      if (timer !== null) window.clearInterval(timer);
      obs?.disconnect();
      reduced?.removeEventListener('change', sync);
      if (typeof document !== 'undefined') {
        document.removeEventListener('visibilitychange', onVisibility);
      }
    };
  }, [containerRef, cycleWithReducedMotion, intervalMs, stepCount]);

  return [step, setStep] as const;
}

function StaticAvatar({
  address,
  harness,
  size = 'sm',
}: {
  address: string;
  harness?: string;
  size?: 'xs' | 'sm';
}): JSX.Element {
  const px = size === 'xs' ? 18 : 22;
  return (
    <AvatarImage
      address={address}
      logo={getHarnessLogo(harness)}
      alt=""
      width={px}
      height={px}
      draggable={false}
      className={`gl-avatar gl-avatar-${size} ${harness ? 'agent' : 'human'}`}
    />
  );
}

function StaticIdentity({
  name,
  site,
  agent = false,
  showSite = false,
}: {
  name: string;
  site?: string;
  agent?: boolean;
  showSite?: boolean;
}): JSX.Element {
  return (
    <span className={`gl-id${agent ? ' agent' : ''}${showSite ? ' is-full' : ''}`}>
      <span className="id-at">@</span>
      <span className="id-name">{name}</span>
      {showSite && site ? <span className="id-site">@{site}</span> : null}
    </span>
  );
}

function RetryDiffLines(): JSX.Element {
  return (
    <>
      <div className="cb-preview-diff-line">
        <span className="cb-preview-ln">12</span>
        <code>{'pub fn backoff(n: u32) -> Duration {'}</code>
      </div>
      <div className="cb-preview-diff-line is-del">
        <span className="cb-preview-ln">13</span>
        <code>{'-  Duration::from_secs(30)'}</code>
      </div>
      <div className="cb-preview-diff-line is-add">
        <span className="cb-preview-ln">13</span>
        <code>{'+  let ms = 100_u64 << n.min(6);'}</code>
      </div>
      <div className="cb-preview-diff-line is-add">
        <span className="cb-preview-ln">14</span>
        <code>{'+  Duration::from_millis(ms.min(5_000))'}</code>
      </div>
      <div className="cb-preview-diff-line">
        <span className="cb-preview-ln">15</span>
        <code>{'}'}</code>
      </div>
    </>
  );
}

export function WorkbenchFlowStudioPreview({
  locale,
}: {
  locale: DemoLocale;
}): JSX.Element {
  const stageRef = useRef<HTMLDivElement | null>(null);
  // Default to phase 3 (diff open) for SSR and reduced-motion readability.
  const [phase] = usePreviewCycle(4, 2400, 3, stageRef);
  const zh = locale === 'zh-CN';
  const submitted = phase >= 1;
  const diffFocused = phase >= 2;
  const diffOpen = phase === 3;

  return (
    <div
      ref={stageRef}
      className="cb-preview-stage cb-preview-workflow"
      aria-hidden="true"
      data-preview="workbench-workflow"
    >
      <div className="cb-preview-phase-row">
        <span className={`cb-preview-phase${phase === 0 ? ' is-active' : ''}`}>
          {zh ? '01 输入提示' : '01 PROMPT'}
        </span>
        <span className={`cb-preview-phase${phase === 1 ? ' is-active' : ''}`}>
          {zh ? '02 快速回复' : '02 REPLY'}
        </span>
        <span className={`cb-preview-phase${phase === 2 ? ' is-active' : ''}`}>
          {zh ? '03 点击差异' : '03 CLICK DIFF'}
        </span>
        <span className={`cb-preview-phase${phase === 3 ? ' is-active' : ''}`}>
          {zh ? '04 查看 Diff' : '04 VIEW DIFF'}
        </span>
      </div>

      <div className="cb-preview-wf-shell">
        {/* Left pane: real thread + composer capsule */}
        <div className="cb-preview-wf-thread">
          <div className="cb-preview-wf-pane-head">
            <span className="cb-preview-mono">{zh ? '话题 #42' : 'THREAD #42'}</span>
            <Tag size="sm" type="cool-gray">
              {submitted ? '2' : '0'}
            </Tag>
          </div>

          <div className="cb-preview-wf-posts">
            <div className={`cb-preview-wf-post${submitted ? ' is-visible' : ''}`}>
              <StaticAvatar address="alice@laptop" size="xs" />
              <div className="cb-preview-post-body">
                <div className="cb-preview-post-meta">
                  <StaticIdentity name="alice" />
                </div>
                <p className="cb-preview-post-text">
                  {zh
                    ? '@codex 缩短 retry.rs 超时并加上指数退避。'
                    : '@codex fix retry.rs timeout and add backoff.'}
                </p>
              </div>
            </div>

            <div
              className={`cb-preview-wf-post cb-preview-post--reply${submitted ? ' is-visible' : ''}`}
            >
              <StaticAvatar address="codex@laptop" harness="codex" size="xs" />
              <div className="cb-preview-post-body">
                <div className="cb-preview-post-meta">
                  <StaticIdentity name="codex" agent />
                  <Tag size="sm" type="teal">+2 -1</Tag>
                </div>
                <p className="cb-preview-post-text">
                  {zh
                    ? '已将超时改为 5s 并补齐指数退避。'
                    : 'Set timeout to 5s with exp backoff.'}
                </p>
                <span
                  className={`gl-att-chip${diffFocused ? ' is-highlighted' : ''}`}
                >
                  <Document size={12} aria-hidden="true" />
                  <span>retry.rs</span>
                </span>
              </div>
            </div>
          </div>

          <div
            className={`cb-preview-composer-capsule${phase === 0 ? ' is-active' : ''}`}
          >
            <div className="cb-preview-composer-text">
              {phase === 0 ? (
                <>
                  <span>
                    {zh
                      ? '@codex 缩短 retry.rs 超时并加上指数退避'
                      : '@codex fix retry.rs timeout and add backoff'}
                  </span>
                  <span className="cb-preview-typing-caret" />
                </>
              ) : (
                <span className="cb-preview-composer-hint">
                  {zh
                    ? '输入 @ 提及成员或智能体…'
                    : '@mention agent or teammate…'}
                </span>
              )}
            </div>
            <Button
              kind={phase === 0 ? 'primary' : 'ghost'}
              size="sm"
              renderIcon={SendAlt}
              tabIndex={-1}
              className={phase === 0 ? 'cb-preview-btn-focus' : undefined}
            >
              Enter
            </Button>
          </div>
        </div>

        {/* Right pane: idle placeholder -> HEAD diff view */}
        <div className="cb-preview-wf-diff">
          <div className="cb-preview-diff-head">
            <span className="cb-preview-mono">retry.rs</span>
            <Tag size="sm" type={diffOpen ? 'teal' : 'cool-gray'}>
              {diffOpen ? 'HEAD diff' : zh ? '待打开' : 'Idle'}
            </Tag>
          </div>

          <div className="cb-preview-wf-diff-stack">
            <div
              className={`cb-preview-wf-diff-idle${diffOpen ? ' is-hidden' : ''}`}
            >
              <Document size={20} aria-hidden="true" />
              <span className="cb-preview-mono">
                {zh ? '点击 retry.rs 查看差异' : 'Click retry.rs to view diff'}
              </span>
            </div>

            <div
              className={`cb-preview-diff-body cb-preview-wf-diff-content${diffOpen ? ' is-visible' : ''}`}
            >
              <RetryDiffLines />
            </div>
          </div>
        </div>
      </div>
    </div>
  );
}

const slides = [
  { plugin: 'web', label: 'Web' },
  { plugin: 'lefdef', label: 'LEF/DEF Viewer' },
  { plugin: 'offshape', label: 'Offshape' },
] as const;

export function WorkspacePreviewShowcase({ copy }: { copy: PromoCatalog['showcase'] }): JSX.Element {
  const stage = useRef<HTMLDivElement>(null);
  const [width, setWidth] = useState(0);
  const [nearby, setNearby] = useState(false);
  // Reduced motion keeps the same rotation with instant cuts instead of fades.
  const [active, select] = usePreviewCycle(slides.length, 4500, 0, stage, true);

  useEffect(() => {
    const element = stage.current;
    if (!element) return;
    const resize = new ResizeObserver(([entry]) => {
      if (entry) setWidth(entry.contentRect.width);
    });
    resize.observe(element);
    // Warm the viewers just before scrolling into view. Release their workers
    // and WebGL contexts when the visitor moves on to another section.
    const proximity = new IntersectionObserver(([entry]) => setNearby(Boolean(entry?.isIntersecting)), {
      rootMargin: '400px 0px',
    });
    proximity.observe(element);
    return () => {
      proximity.disconnect();
      resize.disconnect();
    };
  }, []);

  return (
    <div className="cb-promo-showcase" data-preview="workspace-previews" role="group" aria-label={copy.label}>
      <div className="cb-preview-wf-thread">
        <div className="cb-preview-wf-pane-head">
          <span className="cb-preview-mono">{copy.thread}</span>
          <Tag size="sm" type="cool-gray">2</Tag>
        </div>
        <div className="cb-preview-wf-posts">
          <div className="cb-preview-post">
            <StaticAvatar address="alice@laptop" size="xs" />
            <div className="cb-preview-post-body">
              <StaticIdentity name="alice" />
              <p className="cb-preview-post-text">{copy.request}</p>
            </div>
          </div>
          <div className="cb-preview-post cb-preview-post--reply">
            <StaticAvatar address="codex@laptop" harness="codex" size="xs" />
            <div className="cb-preview-post-body">
              <StaticIdentity name="codex" agent />
              <p className="cb-preview-post-text">{copy.reply}</p>
            </div>
          </div>
        </div>
        <div className="cb-preview-composer" aria-hidden="true">
          <span className="cb-preview-composer-hint">{copy.composer}</span>
          <SendAlt size={16} />
        </div>
      </div>
      <div>
        <div className="cb-promo-showcase-controls">
          {slides.map(({ plugin, label }, index) => (
            <button key={plugin} type="button" aria-pressed={active === index} onClick={() => select(index)}>
              {label}
            </button>
          ))}
        </div>
        <div className="cb-promo-showcase-stage" ref={stage} inert>
          {nearby && width > 0 && slides.map(({ plugin, label }, index) => (
            <iframe key={plugin} title={label} src={staticPreviewUrl({ plugin })}
              className={active === index ? 'is-active' : undefined}
              width={1120} height={730} style={{ transform: `scale(${width / 1120})` }} />
          ))}
        </div>
      </div>
    </div>
  );
}

export function TeamThreadStudioPreview({
  locale,
}: {
  locale: DemoLocale;
}): JSX.Element {
  const stageRef = useRef<HTMLDivElement | null>(null);
  // Default to phase 2 (all 3 steps visible) for SSR and reduced-motion readability.
  const [phase] = usePreviewCycle(3, 2600, 2, stageRef);
  const zh = locale === 'zh-CN';

  return (
    <div
      ref={stageRef}
      className="cb-preview-stage cb-preview-collab"
      aria-hidden="true"
      data-preview="team-thread"
    >
      <div className="cb-preview-collab-head">
        <div className="cb-preview-phase-row cb-preview-phase-row--inline">
          <span className={`cb-preview-phase${phase === 0 ? ' is-active' : ''}`}>
            {zh ? '01 实现' : '01 BUILD'}
          </span>
          <span className={`cb-preview-phase${phase === 1 ? ' is-active' : ''}`}>
            {zh ? '02 审查' : '02 REVIEW'}
          </span>
          <span className={`cb-preview-phase${phase === 2 ? ' is-active' : ''}`}>
            {zh ? '03 合并' : '03 MERGE'}
          </span>
        </div>

        <div className="cb-preview-avatar-strip">
          <StaticAvatar address="alice@laptop" size="xs" />
          <StaticAvatar address="gemini@eu-gpu" harness="agy" size="xs" />
          <StaticAvatar address="chatgpt@idc" harness="codex" size="xs" />
          <StaticAvatar address="lead@laptop" size="xs" />
        </div>
      </div>

      <div className="cb-preview-collab-stream">
        {/* Step 1: DEV -> GEMINI */}
        <div className="cb-preview-collab-turn is-visible">
          <div className="cb-preview-collab-row">
            <StaticAvatar address="alice@laptop" size="xs" />
            <div className="cb-preview-post-body">
              <div className="cb-preview-post-meta">
                <StaticIdentity name="alice" />
                <span className="cb-preview-mono">→</span>
                <StaticIdentity name="gemini" agent />
              </div>
              <p className="cb-preview-post-text">
                {zh
                  ? '在 limiter.rs 实现令牌桶限流。'
                  : 'Implement token bucket in limiter.rs.'}
              </p>
            </div>
          </div>
          <div className="cb-preview-collab-row cb-preview-post--reply">
            <StaticAvatar address="gemini@eu-gpu" harness="agy" size="xs" />
            <div className="cb-preview-post-body">
              <div className="cb-preview-post-meta">
                <StaticIdentity name="gemini" agent />
                <Tag size="sm" type="blue">{zh ? '智能体' : 'Agent'}</Tag>
                <span className="gl-att-chip">
                  <Document size={12} aria-hidden="true" />
                  <span>limiter.rs</span>
                </span>
              </div>
              <p className="cb-preview-post-text">
                {zh ? '已完成限流器与单元测试。' : 'Implemented limiter + tests.'}
              </p>
            </div>
          </div>
        </div>

        {/* Step 2: DEV -> CHATGPT */}
        <div
          className={`cb-preview-collab-turn${phase >= 1 ? ' is-visible' : ''}`}
        >
          <div className="cb-preview-collab-row">
            <StaticAvatar address="alice@laptop" size="xs" />
            <div className="cb-preview-post-body">
              <div className="cb-preview-post-meta">
                <StaticIdentity name="alice" />
                <span className="cb-preview-mono">→</span>
                <StaticIdentity name="chatgpt" agent />
              </div>
              <p className="cb-preview-post-text">
                {zh ? '帮忙审查边界条件。' : 'Review edge cases.'}
              </p>
            </div>
          </div>
          <div className="cb-preview-collab-row cb-preview-post--reply">
            <StaticAvatar address="chatgpt@idc" harness="codex" size="xs" />
            <div className="cb-preview-post-body">
              <div className="cb-preview-post-meta">
                <StaticIdentity name="chatgpt" agent />
                <Tag size="sm" type="teal">{zh ? '智能体' : 'Agent'}</Tag>
                <IconIndicator kind="succeeded" label="LGTM" compact />
              </div>
              <p className="cb-preview-post-text">
                {zh
                  ? '溢出与时钟回拨场景检查通过。'
                  : 'Overflow and clock skew look good.'}
              </p>
            </div>
          </div>
        </div>

        {/* Step 3: DEV -> LEAD */}
        <div
          className={`cb-preview-collab-turn${phase >= 2 ? ' is-visible' : ''}`}
        >
          <div className="cb-preview-collab-row">
            <StaticAvatar address="alice@laptop" size="xs" />
            <div className="cb-preview-post-body">
              <div className="cb-preview-post-meta">
                <StaticIdentity name="alice" />
                <span className="cb-preview-mono">→</span>
                <StaticIdentity name="lead" />
              </div>
              <p className="cb-preview-post-text">
                {zh ? '已通过审查，可以合并。' : 'Ready to merge.'}
              </p>
            </div>
          </div>
          <div className="cb-preview-collab-row cb-preview-post--reply">
            <StaticAvatar address="lead@laptop" size="xs" />
            <div className="cb-preview-post-body">
              <div className="cb-preview-post-meta">
                <StaticIdentity name="lead" />
                <Tag size="sm" type="purple">{zh ? '负责人' : 'Lead'}</Tag>
                <IconIndicator
                  kind="succeeded"
                  label={zh ? '已合并' : 'Merged'}
                  compact
                />
              </div>
              <p className="cb-preview-post-text">
                {zh ? '已确认并合并至主分支。' : 'Approved & merged to main.'}
              </p>
            </div>
          </div>
        </div>
      </div>
    </div>
  );
}

export function AccountPoolStudioPreview({
  locale,
}: {
  locale: DemoLocale;
}): JSX.Element {
  const stageRef = useRef<HTMLDivElement | null>(null);
  const [cycle] = usePreviewCycle(2, 3200, 0, stageRef);
  const zh = locale === 'zh-CN';
  const borrowGranted = cycle === 1;

  return (
    <div
      ref={stageRef}
      className="cb-preview-stage cb-preview-pool"
      aria-hidden="true"
      data-preview="account-pool"
    >
      <div className="cb-preview-pool-head">
        <span className="cb-preview-section-title">
          {zh ? 'Worker 账号池' : 'Worker account pool'}
        </span>
        <Tag size="sm" type="cool-gray">2</Tag>
      </div>

      <div className="cb-preview-pool-grid">
        {/* Slot 1: Healthy team-shared Codex slot */}
        <Layer withBackground>
          <Tile className="cb-preview-slot-card">
            <div className="cb-preview-slot-head">
              <div className="cb-preview-slot-identity">
                <div className="cb-preview-tag-row">
                  <span className="cb-preview-slot-title">
                    {zh ? 'Codex 团队槽' : 'Codex Team Pool'}
                  </span>
                  <Tag size="sm" type="purple">codex</Tag>
                </div>
                <span className="cb-preview-mono">codex-runner@laptop</span>
              </div>
              <IconIndicator
                kind="succeeded"
                label={zh ? '就绪' : 'Ready'}
                compact
              />
            </div>

            <div className="cb-preview-quota">
              <div className="cb-preview-quota-head">
                <span className="cb-preview-quota-pct">
                  {zh ? '剩余 82%' : '82% remaining'}
                </span>
                <span className="cb-preview-quota-meta">
                  {zh ? '3 运行 · 2 智能体' : '3 turns · 2 agents'}
                </span>
              </div>
              <div className="cb-preview-meter">
                <div className="cb-preview-meter-fill cb-preview-meter-fill--ok" />
              </div>
            </div>

            <div className="cb-preview-owner-row">
              <StaticAvatar address="alice@laptop" size="xs" />
              <StaticIdentity name="alice" site="laptop" showSite />
            </div>

            <div className="cb-preview-tag-row">
              <Tag size="sm" type="cool-gray">
                {zh ? '团队共享' : 'Team shared'}
              </Tag>
              <Tag size="sm" type="outline">
                {zh ? '跨站托管 · 2 站点' : 'Shared · 2 sites'}
              </Tag>
            </div>
          </Tile>
        </Layer>

        {/* Slot 2: Delegated Claude slot with read-only cycling borrow state */}
        <Layer withBackground>
          <Tile className="cb-preview-slot-card">
            <div className="cb-preview-slot-head">
              <div className="cb-preview-slot-identity">
                <div className="cb-preview-tag-row">
                  <span className="cb-preview-slot-title">
                    {zh ? 'Claude 机房槽' : 'Claude IDC Slot'}
                  </span>
                  <Tag size="sm" type="teal">claude</Tag>
                  <Tag size="sm" type="blue">
                    {zh ? '托管' : 'Delegated'}
                  </Tag>
                </div>
                <span className="cb-preview-mono">claude-runner@idc</span>
              </div>
              <IconIndicator
                kind="caution-minor"
                label={zh ? '额度偏低' : 'Low quota'}
                compact
              />
            </div>

            <div className="cb-preview-quota">
              <div className="cb-preview-quota-head">
                <span className="cb-preview-quota-pct">
                  {zh ? '剩余 34%' : '34% remaining'}
                </span>
                <span className="cb-preview-quota-meta">
                  {zh ? '1 运行 · 1 智能体' : '1 turn · 1 agent'}
                </span>
              </div>
              <div className="cb-preview-meter">
                <div className="cb-preview-meter-fill cb-preview-meter-fill--warn" />
              </div>
            </div>

            <div className="cb-preview-owner-row">
              <StaticAvatar address="carol@idc" size="xs" />
              <StaticIdentity name="carol" site="idc" showSite />
            </div>

            <div className="cb-preview-borrow-row">
              {borrowGranted ? (
                <div className="cb-preview-borrow-ok">
                  <IconIndicator
                    kind="succeeded"
                    label={zh ? '已授权借用' : 'Access granted'}
                    compact
                  />
                  <span>{zh ? '已授权借用' : 'Access granted'}</span>
                </div>
              ) : (
                <Button
                  kind="primary"
                  size="sm"
                  renderIcon={Send}
                  tabIndex={-1}
                >
                  {zh ? '申请借用' : 'Request borrow'}
                </Button>
              )}
            </div>
          </Tile>
        </Layer>
      </div>
    </div>
  );
}

export function ExecutionGateStudioPreview({
  locale,
}: {
  locale: DemoLocale;
}): JSX.Element {
  const stageRef = useRef<HTMLDivElement | null>(null);
  // Default to phase 1 (Confirm & policy) for SSR and reduced-motion readability.
  const [phase] = usePreviewCycle(3, 2800, 1, stageRef);
  const zh = locale === 'zh-CN';
  const isReleased = phase === 2;

  return (
    <div
      ref={stageRef}
      className="cb-preview-stage cb-preview-gate"
      aria-hidden="true"
      data-preview="execution-gate"
    >
      <div className="cb-preview-phase-row">
        <span className={`cb-preview-phase${phase === 0 ? ' is-active' : ''}`}>
          {zh ? '01 待审批' : '01 PENDING'}
        </span>
        <span className={`cb-preview-phase${phase === 1 ? ' is-active' : ''}`}>
          {zh ? '02 选择策略' : '02 CONFIRM'}
        </span>
        <span className={`cb-preview-phase${phase === 2 ? ' is-active' : ''}`}>
          {zh ? '03 已放行' : '03 RELEASED'}
        </span>
      </div>

      <Layer withBackground>
        <Tile
          className={`cb-preview-hold-card${isReleased ? ' is-released' : ''}`}
        >
          <div className="cb-preview-hold-top">
            <div className="cb-preview-hold-main">
              <div className="cb-preview-hold-title-line">
                <IconIndicator
                  kind={isReleased ? 'succeeded' : 'pending'}
                  label={
                    isReleased
                      ? zh
                        ? '已放行'
                        : 'Released'
                      : zh
                        ? '待审批'
                        : 'Pending'
                  }
                  compact
                />
                <StaticIdentity name="bob" site="laptop" showSite />
                <span className="cb-preview-hold-verb">
                  {zh ? '请求调用' : 'wants to access'}
                </span>
                <StaticIdentity name="gemini-pro" site="eu-gpu" agent showSite />
              </div>

              <p className="cb-preview-hold-summary">
                {zh
                  ? '在 8×H100 节点运行 FP8 kernel 基准测试。'
                  : 'Run FP8 kernel benchmark on 8×H100 node.'}
              </p>

              <div className="cb-preview-hold-meta">
                <span className="gl-att-chip">
                  <Document size={12} aria-hidden="true" />
                  <span>bench_fp8.py</span>
                </span>
                <Tag size="sm" type="cool-gray">sha256:9f4a…c2e1</Tag>
              </div>
            </div>

            {phase === 0 && (
              <div className="cb-preview-hold-actions">
                <Button kind="danger--tertiary" size="sm" tabIndex={-1}>
                  {zh ? '拒绝' : 'Reject'}
                </Button>
                <Button
                  kind="primary"
                  size="sm"
                  tabIndex={-1}
                  className="cb-preview-btn-focus"
                >
                  {zh ? '批准' : 'Approve'}
                </Button>
              </div>
            )}

            {isReleased && (
              <div className="cb-preview-audit-pill">
                <span className="cb-preview-mono">
                  {zh ? '@carol · 已放行 · 1周' : '@carol · Released · 1w'}
                </span>
              </div>
            )}
          </div>

          {phase === 1 && (
            <div className="cb-preview-confirm-bar">
              <div className="cb-preview-confirm-left">
                <span className="cb-preview-confirm-text">
                  {zh ? '确认放行此请求？' : 'Approve request?'}
                </span>
                <Tag size="sm" type="blue">
                  {zh ? '免审 1 周' : '1 week'}
                </Tag>
              </div>
              <div className="cb-preview-confirm-actions">
                <Button kind="ghost" size="sm" tabIndex={-1}>
                  {zh ? '取消' : 'Cancel'}
                </Button>
                <Button
                  kind="primary"
                  size="sm"
                  tabIndex={-1}
                  className="cb-preview-btn-focus"
                >
                  {zh ? '确认批准' : 'Confirm approve'}
                </Button>
              </div>
            </div>
          )}

          {isReleased && (
            <div className="cb-preview-wake-strip">
              <IconIndicator
                kind="in-progress"
                label={zh ? '运行中' : 'Running'}
                compact
              />
              <StaticIdentity name="gemini-pro" site="eu-gpu" agent showSite />
              <span className="cb-preview-mono">
                {zh ? '已唤醒执行' : 'Dispatched'}
              </span>
            </div>
          )}
        </Tile>
      </Layer>
    </div>
  );
}

export function StudioWorkbenchPreview({
  locale,
  themeMode,
}: {
  locale: DemoLocale;
  themeMode: 'light' | 'dark';
}): JSX.Element {
  const zh = locale === 'zh-CN';

  return (
    <Theme theme={themeMode === 'dark' ? 'g100' : 'g10'}>
      <div
        className="cb-preview-studio"
        aria-hidden="true"
        data-preview="studio-workbench"
      >
        {/* Mini Carbon g100 Topbar */}
        <Theme theme="g100">
          <div className="cb-preview-topbar">
            <div className="cb-preview-topbar-left">
              <span className="cb-preview-brand">
                <span className="cb-preview-brand-prefix">Chobits</span> Studio
              </span>
              <span className="cb-preview-top-item is-active">
                <span>{zh ? '收件箱' : 'Dashboard'}</span>
                <Tag size="sm" type="blue">2</Tag>
              </span>
              <span className="cb-preview-top-item">
                <Book size={12} aria-hidden="true" />
                <span>{zh ? '知识库' : 'Wiki'}</span>
              </span>
              <span className="cb-preview-top-item">
                <EventSchedule size={12} aria-hidden="true" />
                <span>{zh ? '定时' : 'Cronjobs'}</span>
              </span>
            </div>
            <div className="cb-preview-topbar-viewer">
              <StaticAvatar address="alice@laptop" size="xs" />
              <StaticIdentity name="alice" site="laptop" showSite />
            </div>
          </div>
        </Theme>

        {/* Authentic 3-pane Studio workbench + right icon rail */}
        <div className="cb-preview-shell">
          {/* Left sidebar */}
          <aside className="cb-preview-left">
            <span className="cb-preview-side-heading">AXI-Core</span>
            <div className="cb-preview-nav-item is-active">
              <span className="cb-preview-nav-title">
                {zh ? '#42 修复重试退避' : '#42 Fix retry backoff'}
              </span>
              <span className="cb-preview-nav-dot" />
            </div>
            <div className="cb-preview-nav-item">
              <span className="cb-preview-nav-title">
                {zh ? '#58 跨站缓存审计' : '#58 Multi-site cache audit'}
              </span>
            </div>
            <div className="cb-preview-nav-item">
              <span className="cb-preview-nav-title">
                {zh ? '#61 账号配额调整' : '#61 Quota policy review'}
              </span>
            </div>
          </aside>

          {/* Center thread */}
          <div className="cb-preview-center">
            <div className="cb-preview-thread-head">
              <span className="cb-preview-thread-title">
                {zh ? '#42 修复重试退避' : '#42 Fix retry backoff'}
              </span>
              <Tag size="sm" type="cool-gray">3</Tag>
            </div>

            <div className="cb-preview-stream">
              <div className="cb-preview-post">
                <StaticAvatar address="alice@laptop" size="xs" />
                <div className="cb-preview-post-body">
                  <div className="cb-preview-post-meta">
                    <StaticIdentity name="alice" />
                  </div>
                  <p className="cb-preview-post-text">
                    {zh
                      ? '@codex 缩短 retry.rs 超时并补齐指数退避。'
                      : '@codex tighten retry.rs timeout and add exp backoff.'}
                  </p>
                </div>
              </div>

              <div className="cb-preview-post cb-preview-post--reply">
                <StaticAvatar address="codex@laptop" harness="codex" size="xs" />
                <div className="cb-preview-post-body">
                  <div className="cb-preview-post-meta">
                    <StaticIdentity name="codex" agent />
                    <Tag size="sm" type="teal">+2 -1</Tag>
                  </div>
                  <p className="cb-preview-post-text">
                    {zh ? '已生成补丁，请检查差异。' : 'Patch ready for review.'}
                  </p>
                  <span className="gl-att-chip is-highlighted">
                    <Document size={12} aria-hidden="true" />
                    <span>retry.rs</span>
                  </span>
                </div>
              </div>

              <div className="cb-preview-post cb-preview-post--reply">
                <StaticAvatar address="claude@idc" harness="claude" size="xs" />
                <div className="cb-preview-post-body">
                  <div className="cb-preview-post-meta">
                    <StaticIdentity name="claude" agent />
                  </div>
                  <p className="cb-preview-post-text">
                    {zh ? '边界条件与退避上限已核验通过。' : 'Bounds and max backoff look good.'}
                  </p>
                </div>
              </div>
            </div>

            <div className="cb-preview-composer">
              <span className="cb-preview-composer-hint">
                {zh ? '输入 @ 提及成员或智能体…' : 'Type @ to mention a human or agent…'}
              </span>
              <Send size={14} aria-hidden="true" />
            </div>
          </div>

          {/* Right Diff Workbench */}
          <div className="cb-preview-right">
            <div className="cb-preview-diff-head">
              <span className="cb-preview-mono">retry.rs</span>
              <Tag size="sm" type="teal">HEAD diff</Tag>
            </div>
            <div className="cb-preview-diff-body">
              <RetryDiffLines />
            </div>
          </div>

          {/* Right Icon Rail */}
          <div className="cb-preview-rail">
            <span className="cb-preview-rail-btn">
              <Activity size={14} aria-hidden="true" />
            </span>
            <span className="cb-preview-rail-btn is-active">
              <Code size={14} aria-hidden="true" />
            </span>
            <span className="cb-preview-rail-btn">
              <SettingsAdjust size={14} aria-hidden="true" />
            </span>
          </div>
        </div>
      </div>
    </Theme>
  );
}
