import { memo } from 'react';
import { Button, Layer, Tag } from '@carbon/react';
import { Close, Layers } from '@carbon/icons-react';
import { useSliceT } from '../../i18n/index';
import { THREAD_MESSAGES } from '../../i18n/threadMessages';

export interface FuseSelectBarProps {
  selectedSeqs: readonly number[];
  valid: boolean;
  skippedOffBranch: number;
  singleChainSuggestion: readonly number[];
  bestSubset: readonly number[];
  busy: boolean;
  onSelectSeqs: (seqs: readonly number[]) => void;
  onClear: () => void;
  onExit: () => void;
  onCompact: () => void;
}

export const FuseSelectBar = memo(function FuseSelectBar({
  selectedSeqs,
  valid,
  skippedOffBranch,
  singleChainSuggestion,
  bestSubset,
  busy,
  onSelectSeqs,
  onClear,
  onExit,
  onCompact,
}: FuseSelectBarProps) {
  const t = useSliceT(THREAD_MESSAGES);
  const count = selectedSeqs.length;
  const rangeLabel = count > 0
    ? (count === 1 ? `#${selectedSeqs[0]}` : `#${selectedSeqs[0]}–#${selectedSeqs[count - 1]}`)
    : '';

  return (
    <Layer className="cb-fuse-select-layer">
      <div className="cb-fuse-select-bar" role="toolbar" aria-label={t('fuseSelectModeBtn')} data-testid="fuse-select-bar">
        <div className="cb-fuse-select-bar-left">
          <Layers size={16} aria-hidden="true" />
          {count === 0 ? (
            <span className="cb-fuse-select-status">{t('fuseSelectEmptyHint')}</span>
          ) : count === 1 ? (
            <>
              <span className="cb-fuse-select-status">{t('fuseSelectOneHint', { seq: selectedSeqs[0]! })}</span>
              {singleChainSuggestion.length >= 2 && (
                <Button
                  kind="ghost"
                  size="sm"
                  data-testid="fuse-select-whole-chain-btn"
                  onClick={() => onSelectSeqs(singleChainSuggestion)}
                >
                  {t('fuseSelectWholeChainBtn', { count: singleChainSuggestion.length })}
                </Button>
              )}
            </>
          ) : valid ? (
            <>
              <span className="cb-fuse-select-status">{t('fuseSelectReadyHint', { count, range: rangeLabel })}</span>
              {skippedOffBranch > 0 && (
                <Tag type="cool-gray" size="sm" data-testid="fuse-skipped-tag">
                  {t('fuseSelectSkippedHint', { count: skippedOffBranch })}
                </Tag>
              )}
            </>
          ) : (
            <>
              <Tag type="red" size="sm" data-testid="fuse-conflict-tag">
                {t('fuseSelectConflictHint')}
              </Tag>
              {bestSubset.length >= 2 && (
                <Button
                  kind="ghost"
                  size="sm"
                  data-testid="fuse-keep-valid-chain-btn"
                  onClick={() => onSelectSeqs(bestSubset)}
                >
                  {t('fuseKeepValidChainBtn', { count: bestSubset.length })}
                </Button>
              )}
            </>
          )}
        </div>

        <div className="cb-fuse-select-bar-actions">
          {count > 0 && (
            <Button
              kind="ghost"
              size="sm"
              data-testid="fuse-clear-selection-btn"
              onClick={onClear}
            >
              {t('fuseClearSelectionBtn')}
            </Button>
          )}
          <Button
            kind="ghost"
            size="sm"
            renderIcon={Close}
            data-testid="fuse-exit-select-btn"
            onClick={onExit}
          >
            {t('fuseExitSelectModeBtn')}
          </Button>
          <Button
            kind="primary"
            size="sm"
            renderIcon={Layers}
            disabled={!valid || busy}
            data-testid="fuse-start-compact-btn"
            onClick={onCompact}
          >
            {t('fuseEnterCompactBtn', { count })}
          </Button>
        </div>
      </div>
    </Layer>
  );
});
