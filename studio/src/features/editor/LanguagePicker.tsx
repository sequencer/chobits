import * as Popover from '@radix-ui/react-popover';
import { Check } from 'lucide-react';
import { useEffect, useId, useRef, useState, type KeyboardEvent } from 'react';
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

/** Status-bar syntax language selector backed by Shiki's bundled grammars. */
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
  const listRef = useRef<HTMLDivElement>(null);

  const available = open ? languages() : [];
  const options = open ? matching(available, query, t('langAutoDetect')) : [];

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
    <Popover.Root
      open={open}
      onOpenChange={(next) => {
        setOpen(next);
        if (next) {
          setQuery('');
          setActive(0);
        }
      }}
    >
      <Popover.Trigger asChild>
        <button
          type="button"
          className="code-status-language"
          title={t('langPickerTitle')}
          aria-label={`${name} (${t('langPickerTitle')})`}
        >
          {name}
        </button>
      </Popover.Trigger>
      <Popover.Portal>
        <Popover.Content
          className="language-picker"
          side="top"
          align="end"
          sideOffset={6}
          collisionPadding={10}
        >
          <input
            type="text"
            role="combobox"
            aria-expanded="true"
            aria-controls={listId}
            aria-autocomplete="list"
            aria-activedescendant={options.length ? `${listId}-${active}` : undefined}
            placeholder={t('langSearchPlaceholder')}
            value={query}
            autoFocus
            autoCapitalize="off"
            autoComplete="off"
            autoCorrect="off"
            spellCheck={false}
            onChange={(event) => {
              setQuery(event.target.value);
              setActive(0);
            }}
            onKeyDown={onKeyDown}
          />
          <div ref={listRef} id={listId} role="listbox" aria-label={t('langPickerTitle')}>
            {options.map((option, index) => (
              <div
                key={option.id ?? '__auto__'}
                id={`${listId}-${index}`}
                role="option"
                aria-selected={index === active}
                data-index={index}
                className="language-option"
                onPointerMove={() => setActive(index)}
                onClick={() => choose(option)}
              >
                <span>{option.name}</span>
                {option.id === chosen && <Check size={14} aria-hidden="true" />}
              </div>
            ))}
            {!options.length && <p className="language-none">{t('langNoMatch')}</p>}
          </div>
        </Popover.Content>
      </Popover.Portal>
    </Popover.Root>
  );
}
