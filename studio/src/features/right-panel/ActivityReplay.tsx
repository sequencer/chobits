import { useEffect, useEffectEvent, useState, type ComponentProps } from 'react';
import {
  Accordion,
  AccordionItem,
  Button,
  IconButton,
  InlineLoading,
  InlineNotification,
  Layer,
  Tile,
  preview__IconIndicator as IconIndicator,
} from '@carbon/react';

type IconIndicatorKind = ComponentProps<typeof IconIndicator>['kind'];
import { Pause, Play, Renew, SkipBack, SkipForward } from '@carbon/icons-react';
import { apiGetTurnActivities, type ActivityPage } from '../../api/httpClient';
import { translateRunStatus } from '../../i18n/common';
import { useI18n, useSliceT } from '../../i18n/index';
import { PANEL_MESSAGES } from '../../i18n/panelMessages';
import { formatLocalTime } from '../../lib/localTime';
import './workbench.scss';

interface ReplayProps {
  turnId: string;
  attemptId: string;
}

function mapRunStatusToIndicator(status: string): IconIndicatorKind {
  switch (status) {
    case 'running':
      return 'in-progress';
    case 'completed':
      return 'succeeded';
    case 'failed':
    case 'session_lost':
    case 'expired':
      return 'failed';
    case 'cancelled':
    case 'uncertain':
      return 'caution-major';
    default:
      return 'informative';
  }
}

function mapActivityStatusToIndicator(status?: string): IconIndicatorKind {
  if (status === 'running') return 'in-progress';
  if (status === 'error') return 'failed';
  return 'succeeded';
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
    <Tile className="cb-wb-replay-card">
      <Accordion size="sm" align="end">
        <AccordionItem
          title={tp('replayHistory')}
          open={open}
          onHeadingClick={({ isOpen }) => {
            setOpen(isOpen);
            if (!isOpen) refresh();
          }}
        >
          <div className="cb-wb-replay-body">
            <div className="cb-wb-replay-controls">
              <IconButton
                kind="ghost"
                size="sm"
                label={tp('replayPrevious')}
                disabled={blocked || atStart}
                onClick={() => {
                  setPlaying(false);
                  step(-1);
                }}
              >
                <SkipBack size={16} />
              </IconButton>

              <Button
                kind="tertiary"
                size="sm"
                renderIcon={playing ? Pause : Play}
                disabled={blocked || atEnd}
                onClick={() => setPlaying((prev) => !prev)}
              >
                {tp(playing ? 'replayPause' : 'replayPlay')}
              </Button>

              <IconButton
                kind="ghost"
                size="sm"
                label={tp('replayNext')}
                disabled={blocked || atEnd}
                onClick={() => {
                  setPlaying(false);
                  step(1);
                }}
              >
                <SkipForward size={16} />
              </IconButton>

              <IconButton
                kind="ghost"
                size="sm"
                label={tp('refreshBtn')}
                disabled={loading}
                onClick={refresh}
              >
                <Renew size={16} />
              </IconButton>
            </div>

            {loading && <InlineLoading description={tp('replayLoading')} />}

            {failed && (
              <InlineNotification
                kind="error"
                lowContrast
                hideCloseButton
                title={tp('replayError')}
              />
            )}

            {event && current && (
              <Layer withBackground>
                <Tile className="cb-wb-event-card">
                  <div className="cb-wb-row-between">
                    <span className="cb-wb-card-sub">
                      #{current.activity_seq} · {formatLocalTime(event.time)}
                    </span>
                  </div>
                  {event.kind === 'run' ? (
                    <IconIndicator
                      kind={mapRunStatusToIndicator(event.status)}
                      label={translateRunStatus(event.status, tc)}
                    />
                  ) : (
                    <>
                      <IconIndicator
                        kind={mapActivityStatusToIndicator(event.status)}
                        label={event.label}
                      />
                      {event.detail && <div className="cb-wb-event-detail">{event.detail}</div>}
                    </>
                  )}
                </Tile>
              </Layer>
            )}

            {!loading && !failed && !event && (
              <p role="status" className="cb-wb-helper">
                {tp('replayEmpty')}
              </p>
            )}
          </div>
        </AccordionItem>
      </Accordion>
    </Tile>
  );
}
