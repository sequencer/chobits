import { useEffect, useId, useRef, useState, type KeyboardEvent } from 'react';
import { Layer, Popover, PopoverContent, Search } from '@carbon/react';
import { Checkmark } from '@carbon/icons-react';
import { useSliceT } from '../../i18n';
import { PANEL_MESSAGES } from '../../i18n/panelMessages';

export interface LanguageOptionInfo {
  id: string;
  name: string;
}

interface Option {
  id: string | undefined;
  name: string;
}

function matching(
  languages: readonly LanguageOptionInfo[],
  query: string,
  autoLabel: string,
): Option[] {
  const autoOption: Option = { id: undefined, name: autoLabel };
  const wanted = query.trim().toLowerCase();
  if (!wanted) return [autoOption, ...languages];
  const holds = (text: string, start: boolean) =>
    start ? text.toLowerCase().startsWith(wanted) : text.toLowerCase().includes(wanted);
  const found = languages.filter((each) => holds(each.name, false) || holds(each.id, false));
  const first = found.filter((each) => holds(each.name, true) || holds(each.id, true));
  return [...first, ...found.filter((each) => !first.includes(each))];
}

/** Status-bar syntax language selector backed by Shiki's bundled grammars using Carbon Popover + Search. */
export function LanguagePicker({
  name,
  chosen,
  languages,
  onChoose,
}: {
  name: string;
  chosen: string | undefined;
  languages: () => readonly LanguageOptionInfo[];
  onChoose: (id: string | undefined) => void;
}) {
  const t = useSliceT(PANEL_MESSAGES);
  const [open, setOpen] = useState(false);
  const [query, setQuery] = useState('');
  const [active, setActive] = useState(0);
  const listId = useId();
  const searchId = useId();
  const listRef = useRef<HTMLDivElement>(null);
  const searchRef = useRef<HTMLInputElement>(null);

  const available = open ? languages() : [];
  const options = open ? matching(available, query, t('langAutoDetect')) : [];

  useEffect(() => {
    if (!open) return;
    requestAnimationFrame(() => searchRef.current?.focus());
  }, [open]);

  useEffect(() => {
    listRef.current
      ?.querySelector(`[data-index="${active}"]`)
      ?.scrollIntoView({ block: 'nearest' });
  }, [active, options.length]);

  const choose = (option: Option | undefined) => {
    if (!option) return;
    onChoose(option.id);
    setOpen(false);
  };

  const onKeyDown = (event: KeyboardEvent<HTMLInputElement>) => {
    if (event.key === 'Escape') {
      event.preventDefault();
      setOpen(false);
      return;
    }
    if (event.key === 'ArrowDown' || event.key === 'ArrowUp') {
      if (!options.length) return;
      event.preventDefault();
      const step = event.key === 'ArrowDown' ? 1 : -1;
      setActive((current) => (current + step + options.length) % options.length);
    } else if (event.key === 'Enter' && options.length) {
      event.preventDefault();
      choose(options[active] ?? options[0]);
    } else if (event.key === 'Home' && options.length) {
      event.preventDefault();
      setActive(0);
    } else if (event.key === 'End' && options.length) {
      event.preventDefault();
      setActive(options.length - 1);
    }
  };

  return (
    <Popover
      open={open}
      onRequestClose={() => setOpen(false)}
      align="top-end"
      dropShadow
      border
    >
      <button
        type="button"
        className="cb-status-trigger"
        title={t('langPickerTitle')}
        aria-expanded={open}
        aria-haspopup="dialog"
        aria-label={`${name} (${t('langPickerTitle')})`}
        onClick={() => {
          setOpen((prev) => {
            const next = !prev;
            if (next) {
              setQuery('');
              setActive(0);
            }
            return next;
          });
        }}
      >
        {name}
      </button>
      <PopoverContent>
        <Layer>
          <div className="cb-lang-picker-content">
            <Search
              ref={searchRef}
              id={searchId}
              size="sm"
              labelText={t('langPickerTitle')}
              placeholder={t('langSearchPlaceholder')}
              closeButtonLabelText={t('dtFilterClear')}
              value={query}
              role="combobox"
              aria-expanded={open}
              aria-controls={listId}
              aria-autocomplete="list"
              aria-activedescendant={options.length ? `${listId}-${active}` : undefined}
              onChange={(event) => {
                setQuery(event.target.value);
                setActive(0);
              }}
              onClear={() => {
                setQuery('');
                setActive(0);
              }}
              onKeyDown={onKeyDown}
            />
            <div
              ref={listRef}
              id={listId}
              role="listbox"
              aria-label={t('langPickerTitle')}
              className="cb-lang-picker-list"
            >
              {options.map((option, index) => (
                <button
                  key={option.id ?? '__auto__'}
                  id={`${listId}-${index}`}
                  type="button"
                  role="option"
                  tabIndex={-1}
                  aria-selected={index === active}
                  data-index={index}
                  className="cb-lang-option"
                  onPointerMove={() => setActive(index)}
                  onClick={() => choose(option)}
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
}
