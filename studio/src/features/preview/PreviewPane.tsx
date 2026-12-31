import { useCallback, useContext, useEffect, useRef, useState } from 'react';
import { Button, Modal, InlineLoading, InlineNotification } from '@carbon/react';
import { Add, Launch, Maximize, Pin, PinFilled, Renew, Stop, TrashCan } from '@carbon/icons-react';
import { previewApi, type PreviewPlugin, type PreviewWorkspace } from '../../api/httpClient';
import { formatServiceErrorMessage } from '../../api/studioHelpers';
import { FastIconButton as IconButton } from '../../components/FastCarbon';
import { useI18n, useSliceT } from '../../i18n';
import { PREVIEW_MESSAGES } from '../../i18n/previewMessages';
import { historyKey, ordered, readHistory, type HistoryEntry } from './history';
import { LIMIT, type PreviewSessions, useSessions, type Session } from './PreviewSessions';
import { StopPreviews } from './StopPreviews';
import { Replacement } from './Replacement';
import { PreviewSetup } from './PreviewSetup';
import { StaticPreviewContext } from './StaticPreviewContext';
import '../../styles/carbon-inline-loading.scss';
import './preview.scss';

async function navigate(threadId: string, id: string, target: string, signal?: AbortSignal) {
  const { origin, ticket } = await previewApi.ticket(threadId, id);
  if (signal?.aborted) return;
  // A single-use POST avoids putting credentials in URLs, logs and referrers.
  const form = document.createElement('form');
  form.method = 'POST';
  form.action = origin + '/__chobits/session';
  form.target = target;
  const input = document.createElement('input');
  input.type = 'hidden';
  input.name = 'ticket';
  input.value = ticket;
  form.append(input);
  document.body.append(form);
  form.submit();
  form.remove();
}

function PreviewFrame({ threadId, item, visible, stop, fail, minimumWidth }: {
  threadId: string; item: PreviewWorkspace['active'][number]; visible: boolean;
  stop: () => void; fail: (e: unknown) => void; minimumWidth?: number;
}) {
  const t = useSliceT(PREVIEW_MESSAGES);
  const staticUrl = useContext(StaticPreviewContext)?.(item.id);
  const viewport = useRef<HTMLDivElement>(null);
  const [scale, setScale] = useState(1);
  useEffect(() => {
    if (!minimumWidth || !viewport.current) return;
    const observer = new ResizeObserver(([entry]) => {
      if (entry?.contentRect.width) setScale(Math.min(1, entry.contentRect.width / minimumWidth));
    });
    observer.observe(viewport.current);
    return () => observer.disconnect();
  }, [minimumWidth]);
  const [target] = useState(() => 'preview-' + crypto.randomUUID());
  const [revision, setRevision] = useState(0);
  useEffect(() => {
    if (staticUrl) return;
    const controller = new AbortController();
    void navigate(threadId, item.id, target, controller.signal).catch(fail);
    return () => controller.abort();
  }, [threadId, item.id, target, revision, fail, staticUrl]);
  function external() {
    if (staticUrl) {
      window.open(staticUrl, '_blank', 'noopener');
      return;
    }
    const name = crypto.randomUUID();
    const tab = window.open('about:blank', name);
    if (tab) tab.opener = null;
    void navigate(threadId, item.id, name).catch((e) => { tab?.close(); fail(e); });
  }
  return <section className="cb-preview-frame" hidden={!visible}>
    <div className="cb-preview-tools">
      <strong>{item.name}</strong>
      <IconButton size="sm" kind="ghost" label={t('refresh')} onClick={() => setRevision((r) => r + 1)}><Renew /></IconButton>
      <IconButton size="sm" kind="ghost" label={t('full')} onClick={() => void viewport.current?.requestFullscreen().catch(fail)}><Maximize /></IconButton>
      <IconButton size="sm" kind="ghost" label={t('external')} onClick={external}><Launch /></IconButton>
      <IconButton size="sm" kind="danger--ghost" label={t('stop')} onClick={stop}><Stop /></IconButton>
    </div>
    <div ref={viewport} className="cb-preview-viewport">
      <iframe key={staticUrl ? revision : 0} src={staticUrl} name={target} title={item.name} allowFullScreen referrerPolicy="no-referrer"
        style={{ width: `${100 / scale}%`, height: `${100 / scale}%`, transform: `scale(${scale})` }}
        sandbox="allow-forms allow-scripts allow-same-origin allow-downloads allow-modals" />
    </div>
  </section>;
}

type Item = PreviewWorkspace['active'][number];

export default function PreviewPane({ threadId, visible, sessions, label }: {
  threadId: string; visible: boolean; sessions: PreviewSessions; label: string;
}) {
  const { items, pending } = useSessions(sessions);
  const busy = pending !== null;
  const opened = items.filter((item) => item.threadId === threadId);
  const [stopping, setStopping] = useState<Session>();
  const [target, setTarget] = useState<Item>();
  const [replace, choose] = useState<Session>();
  const { locale, tc } = useI18n();
  const t = useSliceT(PREVIEW_MESSAGES);
  const [workspace, setWorkspace] = useState<PreviewWorkspace>();
  const [plugins, setPlugins] = useState<PreviewPlugin[]>([]);
  const [active, setActive] = useState('');

  const [history, setHistory] = useState<HistoryEntry[]>([]);
  const [setup, setSetup] = useState<{ plugin: PreviewPlugin; entry?: HistoryEntry }>();
  const [error, setError] = useState('');
  const fail = useCallback((e: unknown) => setError(formatServiceErrorMessage(e, locale)), [locale]);
  const request = useRef(0);
  const refresh = useCallback(async () => {
    const before = sessions.read();
    const seq = ++request.current;
    try {
      const [catalog, ws] = await Promise.all([previewApi.catalog(), previewApi.list(threadId)]);
      if (seq !== request.current) return;
      if (!before.pending && before === sessions.read()) {
        sessions.retain((s) => s.threadId !== threadId || ws.active.some((item) => item.id === s.id));
      }
      setWorkspace(ws);
      setPlugins(catalog.plugins.filter((p) => p.enabled).map((p) => p.manifest));
      setHistory(ordered(readHistory(historyKey(ws))));
    } catch (e) { if (seq === request.current) fail(e); }
  }, [threadId, fail, sessions]);
  if (active && !opened.some((s) => s.id === active)) setActive('');
  if (!visible && target) setTarget(undefined);
  if (!visible && setup) setSetup(undefined);
  useEffect(() => {
    if (!visible || busy) return;
    const reload = () => { void refresh(); };
    reload();
    window.addEventListener('focus', reload);
    return () => window.removeEventListener('focus', reload);
  }, [refresh, visible, busy, items]);
  function store(entries: HistoryEntry[]) {
    if (!workspace) return;
    const next = ordered(entries);
    try {
      localStorage.setItem(historyKey(workspace), JSON.stringify(next));
      setHistory(next);
    } catch { setError(t('failedSave')); }
  }
  async function connect(item: Item, victim?: Session) {
    if (opened.some((s) => s.id === item.id)) { setActive(item.id); return; }
    if (items.length >= LIMIT && !victim) {
      choose(undefined);
      setTarget(item);
      return;
    }
    try {
      await sessions.open(threadId, label, item, victim, { busy: t('busy'), limit: t('limit') });
      setActive(item.id);
    } catch (e) { fail(e); }
    finally { setTarget(undefined); }
  }
  if (!visible && stopping) setStopping(undefined);
  return <section className="cb-previews" hidden={!visible} aria-label={t('title')}>
    <div className="cb-preview-tabs" role="group" aria-label={t('active')}>
      <IconButton kind="ghost" size="sm" label={t('new')} aria-pressed={!active}
        onClick={() => { setActive(''); void refresh(); }}><Add /></IconButton>
      {workspace?.active.map((item) => <button key={item.id} title={item.name} aria-pressed={item.id === active}
        onClick={() => void connect(item)}>{item.name}</button>)}
    </div>
    {error && (
      <div className="cb-preview-tools">
        <InlineNotification lowContrast kind="error" title={t('error')} subtitle={error}
          onCloseButtonClick={() => setError('')} />
        <Button kind="ghost" size="sm" onClick={() => { setError(''); void refresh(); }}>{t('retry')}</Button>
      </div>
    )}
    {!workspace && !error && <InlineLoading description={t('title')} />}
    {workspace && !active && <div className="cb-preview-launcher">
      <h2>{t('launching')}</h2>
      {!plugins.length && <p>{t('disabled')}</p>}
      {plugins.map((plugin) => <button className="cb-preview-plugin" key={plugin.id} onClick={() => setSetup({ plugin })}>
        <strong>{plugin.name}</strong><Add size={20} aria-hidden="true" />
        <span>{plugin.description}</span>
      </button>)}
      {history.length > 0 && <>
        <div className="cb-preview-tools"><strong>{t('recent')}</strong>
          <Button size="sm" kind="ghost" onClick={() => store([])}>{t('clear')}</Button>
        </div>
        <p className="cb-preview-hint">{t('historyHint')}</p>
        {history.map((entry) => {
          const plugin = plugins.find((p) => p.id === entry.plugin && p.version === entry.version);
          return <div className="cb-preview-tools" key={entry.id}>
            <button className="cb-preview-recent" disabled={!plugin}
              onClick={() => plugin && setSetup({ plugin, entry })}>
              {entry.name}<span>{plugin?.name ?? entry.plugin} · {new Date(entry.lastUsed).toLocaleString()}</span>
            </button>
            <IconButton size="sm" kind="ghost" label={entry.pinned ? t('unpin') : t('pin')}
              onClick={() => store(history.map((v) => v.id === entry.id ? { ...entry, pinned: !entry.pinned } : v))}>
              {entry.pinned ? <PinFilled /> : <Pin />}
            </IconButton>
            <IconButton size="sm" kind="ghost" label={t('remove')} onClick={() => store(history.filter((v) => v.id !== entry.id))}><TrashCan /></IconButton>
          </div>;
        })}
      </>}
    </div>}
    {opened.map((item) =>
      <PreviewFrame key={item.id} item={item} visible={active === item.id} threadId={threadId}
        minimumWidth={plugins.find((p) => p.id === item.plugin)?.minimumWidth}
        stop={() => setStopping(item)} fail={fail} />)}
    {stopping && visible && <StopPreviews sessions={sessions} targets={[stopping]} cancel={() => setStopping(undefined)} />}
    {target && visible && <Modal open danger modalHeading={t('replace')} onRequestClose={() => setTarget(undefined)}
      primaryButtonText={t('replace')} secondaryButtonText={tc('cancel')}
      primaryButtonDisabled={busy || (items.length >= LIMIT && (!replace || !items.includes(replace)))}
      onRequestSubmit={() => void connect(target, replace)}>
      <Replacement items={items} selected={replace} choose={choose} />
    </Modal>}
    {setup && visible && <PreviewSetup sessions={sessions} label={label} threadId={threadId} {...setup} close={() => setSetup(undefined)}
      opened={(id, saved) => {
        if (saved) store([saved, ...history.filter((v) => v.id !== saved.id)]);
        setSetup(undefined);
        setActive(id);
      }} />}
  </section>;
}
