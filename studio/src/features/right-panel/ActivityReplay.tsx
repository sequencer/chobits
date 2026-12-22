import { useEffect, useEffectEvent, useState } from 'react';
import { ChevronDown, ChevronRight, Pause, Play, RefreshCw, StepBack, StepForward } from 'lucide-react';
import { apiGetTurnActivities, type ActivityPage } from '../../api/httpClient';
import { translateRunStatus } from '../../i18n/common';
import { useI18n, useSliceT } from '../../i18n/index';
import { PANEL_MESSAGES } from '../../i18n/panelMessages';
import { formatLocalTime } from '../../lib/localTime';

interface ReplayProps {
  turnId: string;
  attemptId: string;
}

// Replay is local to the inspector. It never rewinds the live run or its trace.
export function ActivityReplay({ turnId, attemptId }: ReplayProps) {
  const tp = useSliceT(PANEL_MESSAGES);
  const { tc } = useI18n();
  const [open, setOpen] = useState(false);
  const [playing, setPlaying] = useState(false);
  const [page, setPage] = useState<ActivityPage>();
  const [position, setPosition] = useState(0);
  const [failed, setFailed] = useState(false);
  const [loading, setLoading] = useState(false);
  // Retain only the current page and the cursors needed to step backwards.
  const [request, setRequest] = useState({ cursors: [0], index: 0 });
  const after = request.cursors.at(-1)!;
  const current = page?.activities[position];
  const atStart = position === 0 && after === 0;
  const atEnd = !page || (!page.has_more && position + 1 >= page.activities.length);

  useEffect(() => {
    if (!open) return;
    const controller = new AbortController();
    setLoading(true);
    setFailed(false);
    apiGetTurnActivities(turnId, attemptId, after, controller.signal)
      .then((result) => {
        if (controller.signal.aborted) return;
        setPage(result);
        const last = Math.max(0, result.activities.length - 1);
        setPosition(request.index < 0 ? last : Math.min(request.index, last));
      })
      .catch(() => {
        if (controller.signal.aborted) return;
        setFailed(true);
        setPlaying(false);
      })
      .finally(() => {
        if (!controller.signal.aborted) setLoading(false);
      });
    return () => controller.abort();
  }, [open, turnId, attemptId, after, request]);

  function step(direction: 1 | -1) {
    if (!page || !current || loading || failed) return;
    if (direction === 1 && position + 1 === page.activities.length && page.has_more) {
      setRequest({ cursors: [...request.cursors, current.activity_seq], index: 0 });
    } else if (direction === -1 && position === 0 && !atStart) {
      setRequest({ cursors: request.cursors.slice(0, -1), index: -1 });
    } else if (direction === 1 ? !atEnd : !atStart) {
      setPosition(position + direction);
    }
  }

  const advance = useEffectEvent(() => step(1));

  useEffect(() => {
    if (!open || !playing || loading) return;
    if (atEnd) {
      setPlaying(false);
      return;
    }
    const timer = setTimeout(() => advance(), 1000);
    return () => clearTimeout(timer);
  }, [open, playing, loading, atEnd, page, position]);

  const event = current?.event;
  const blocked = loading || failed || !current;
  function refresh() {
    setPlaying(false);
    setRequest({ ...request, index: failed || loading ? request.index : position });
  }

  return (
    <details
      className="dsh-card"
      onToggle={(e) => {
        setOpen(e.currentTarget.open);
        if (!e.currentTarget.open) refresh();
      }}
    >
      <summary className="dsh-card-title" style={{ cursor: 'pointer' }}>
        {open ? <ChevronDown size={14} /> : <ChevronRight size={14} />}
        {tp('replayHistory')}
      </summary>
      {open && (
        <div style={{ display: 'grid', gap: 8, marginTop: 8 }}>
          <div className="dsh-card-head">
            <button
              type="button"
              className="btn-sm"
              aria-label={tp('replayPrevious')}
              disabled={blocked || atStart}
              onClick={() => { setPlaying(false); step(-1); }}
            >
              <StepBack size={14} />
            </button>
            <button
              type="button"
              className="btn-sm"
              disabled={blocked || atEnd}
              onClick={() => setPlaying(!playing)}
            >
              {playing ? <Pause size={14} /> : <Play size={14} />}
              {tp(playing ? 'replayPause' : 'replayPlay')}
            </button>
            <button
              type="button"
              className="btn-sm"
              aria-label={tp('replayNext')}
              disabled={blocked || atEnd}
              onClick={() => { setPlaying(false); step(1); }}
            >
              <StepForward size={14} />
            </button>
            <button
              type="button"
              className="btn-sm"
              aria-label={tp('refreshBtn')}
              disabled={loading}
              onClick={refresh}
            >
              <RefreshCw size={14} />
            </button>
          </div>
          {event && current && (
            <div className="tool-item">
              <span className="dsh-card-sub mono">
                #{current.activity_seq} · {formatLocalTime(event.time)}
              </span>
              {event.kind === 'run' ? (
                <strong>{translateRunStatus(event.status, tc)}</strong>
              ) : (
                <>
                  <strong>
                    {event.status === 'running' ? '●' : event.status === 'error' ? '✕' : '✓'} {event.label}
                  </strong>
                  <div className="mono" style={{ overflowWrap: 'anywhere' }}>{event.detail}</div>
                </>
              )}
            </div>
          )}
          {(failed || !event) && (
            <span role="status" className="dsh-card-sub">
              {tp(failed ? 'replayError' : loading ? 'replayLoading' : 'replayEmpty')}
            </span>
          )}
        </div>
      )}
    </details>
  );
}
