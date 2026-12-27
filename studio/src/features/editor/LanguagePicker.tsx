import { memo, useEffect, useId, useMemo, useRef, useState, type KeyboardEvent } from 'react';
import { Layer, Popover, PopoverContent, Search } from '@carbon/react';
import { Checkmark } from '@carbon/icons-react';
import { useSliceT } from '../../i18n';
import { PANEL_MESSAGES } from '../../i18n/panelMessages';
import '../../styles/carbon-popover.scss';

export interface LanguageOptionInfo { id: string; name: string; }
interface Option { id: string | undefined; name: string; }

function matching(languages: readonly LanguageOptionInfo[], query: string, autoLabel: string): Option[] {
  const wanted = query.trim().toLowerCase();
  if (!wanted) return [{ id: undefined, name: autoLabel }, ...languages];
  const starts: LanguageOptionInfo[] = [];
  const contains: LanguageOptionInfo[] = [];
  for (const lang of languages) {
    const n = lang.name.toLowerCase();
    const id = lang.id.toLowerCase();
    if (n.startsWith(wanted) || id.startsWith(wanted)) starts.push(lang);
    else if (n.includes(wanted) || id.includes(wanted)) contains.push(lang);
  }
  return [...starts, ...contains];
}

/** Status-bar syntax language selector backed by Shiki's bundled grammars using Carbon Popover + Search. */
export const LanguagePicker = memo(function LanguagePicker({
  name, chosen, languages, loadLanguages, onChoose,
}: {
  name: string;
  chosen: string | undefined;
  languages: () => readonly LanguageOptionInfo[];
  loadLanguages?: () => Promise<readonly LanguageOptionInfo[]>;
  onChoose: (id: string | undefined) => void;
}) {
  const t = useSliceT(PANEL_MESSAGES);
  const [open, setOpen] = useState(false);
  const [query, setQuery] = useState('');
  const [active, setActive] = useState(0);
  const [loadedLangs, setLoadedLangs] = useState<readonly LanguageOptionInfo[] | null>(null);
  const listId = useId();
  const searchId = useId();
  const listRef = useRef<HTMLDivElement>(null);
  const searchRef = useRef<HTMLInputElement>(null);

  const autoLabel = t('langAutoDetect');
  const options = useMemo(
    () => (open ? matching(loadedLangs ?? languages(), query, autoLabel) : []),
    [open, loadedLangs, languages, query, autoLabel],
  );

  useEffect(() => {
    if (!open || !loadLanguages || loadedLangs) return undefined;
    let cancelled = false;
    void loadLanguages().then((list) => {
      if (!cancelled) setLoadedLangs(list);
    });
    return () => { cancelled = true; };
  }, [open, loadLanguages, loadedLangs]);

  useEffect(() => { if (open) requestAnimationFrame(() => searchRef.current?.focus()); }, [open]);
  useEffect(() => { listRef.current?.querySelector(`[data-index="${active}"]`)?.scrollIntoView({ block: 'nearest' }); }, [active, options.length]);

  const choose = (option: Option | undefined) => {
    if (!option) return;
    onChoose(option.id);
    setOpen(false);
  };

  const onKeyDown = (e: KeyboardEvent<HTMLInputElement>) => {
    if (e.key === 'Escape') { e.preventDefault(); return setOpen(false); }
    if (!options.length) return;
    if (e.key === 'ArrowDown' || e.key === 'ArrowUp') {
      e.preventDefault();
      setActive((c) => (c + (e.key === 'ArrowDown' ? 1 : -1) + options.length) % options.length);
    } else if (e.key === 'Enter') { e.preventDefault(); choose(options[active] ?? options[0]); }
    else if (e.key === 'Home') { e.preventDefault(); setActive(0); }
    else if (e.key === 'End') { e.preventDefault(); setActive(options.length - 1); }
  };

  const trigger = (
    <button
      type="button" className="cb-status-trigger" title={t('langPickerTitle')}
      aria-expanded={open} aria-haspopup="dialog" aria-label={`${name} (${t('langPickerTitle')})`}
      onClick={() => {
        if (!open) { setQuery(''); setActive(0); }
        setOpen(!open);
      }}
    >
      {name}
    </button>
  );

  if (!open) return trigger;

  return (
    <Popover open onRequestClose={() => setOpen(false)} align="top-end" dropShadow border>
      {trigger}
      <PopoverContent>
        <Layer>
          <div className="cb-lang-picker-content">
            <Search
              ref={searchRef} id={searchId} size="sm" labelText={t('langPickerTitle')}
              placeholder={t('langSearchPlaceholder')} closeButtonLabelText={t('dtFilterClear')}
              value={query} role="combobox" aria-expanded={open} aria-controls={listId} aria-autocomplete="list"
              aria-activedescendant={options.length ? `${listId}-${active}` : undefined}
              onChange={(e) => { setQuery(e.target.value); setActive(0); }}
              onClear={() => { setQuery(''); setActive(0); }}
              onKeyDown={onKeyDown}
            />
            <div ref={listRef} id={listId} role="listbox" aria-label={t('langPickerTitle')} className="cb-lang-picker-list">
              {options.map((option, index) => (
                <button
                  key={option.id ?? '__auto__'} id={`${listId}-${index}`} type="button" role="option" tabIndex={-1}
                  aria-selected={index === active} data-index={index} className="cb-lang-option"
                  onPointerMove={() => setActive(index)} onClick={() => choose(option)}
                >
                  <span>{option.name}</span>
                  {option.id === chosen && <Checkmark size={16} aria-hidden="true" />}
                </button>
              ))}
              {!options.length && <p className="cb-lang-none">{t('langNoMatch')}</p>}
            </div>
          </div>
        </Layer>
      </PopoverContent>
    </Popover>
  );
});
