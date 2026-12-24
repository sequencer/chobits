import { forwardRef, useEffect, useRef, useState, type ButtonHTMLAttributes, type ComponentType, type HTMLAttributes, type ReactNode } from 'react';
import { Checkmark, Copy } from '@carbon/icons-react';

export interface FastTagProps extends HTMLAttributes<HTMLElement> {
  type?: string;
  size?: 'sm' | 'md' | 'lg';
  renderIcon?: ComponentType<{ size?: number; 'aria-hidden'?: boolean }>;
  disabled?: boolean;
  children?: ReactNode;
}

/**
 * Zero-reflow Carbon Tag: renders identical `.cds--tag` DOM & tokens without
 * Carbon's `useLayoutEffect` `offsetWidth < scrollWidth` ellipsis probe.
 */
export const FastTag = forwardRef<HTMLElement, FastTagProps>(function FastTag(
  { type, size = 'md', className, renderIcon: Icon, disabled, title, onClick, children, ...rest },
  ref,
) {
  const cls = [
    'cds--tag',
    size ? `cds--tag--${size} cds--layout--size-${size}` : '',
    type ? `cds--tag--${type}` : '',
    disabled ? 'cds--tag--disabled' : '',
    className ?? '',
  ]
    .filter(Boolean)
    .join(' ');
  const resolvedTitle = title ?? (typeof children === 'string' ? children : undefined);
  const content = (
    <>
      {Icon && size !== 'sm' && (
        <div className="cds--tag__custom-icon">
          <Icon aria-hidden />
        </div>
      )}
      <span className="cds--tag__label" title={resolvedTitle}>
        {children}
      </span>
    </>
  );
  if (onClick) {
    return (
      <button
        ref={ref as React.Ref<HTMLButtonElement>}
        type="button"
        disabled={disabled}
        className={cls}
        title={resolvedTitle}
        onClick={onClick}
        {...(rest as ButtonHTMLAttributes<HTMLButtonElement>)}
      >
        {content}
      </button>
    );
  }
  return (
    <div ref={ref as React.Ref<HTMLDivElement>} className={cls} title={resolvedTitle} {...rest}>
      {content}
    </div>
  );
});

export interface FastIconButtonProps extends ButtonHTMLAttributes<HTMLButtonElement> {
  label: string;
  kind?: string;
  size?: 'sm' | 'md' | 'lg' | 'xl' | '2xl';
  isSelected?: boolean;
  align?: string;
  autoAlign?: boolean;
  badgeCount?: number;
  closeOnActivation?: boolean;
  defaultOpen?: boolean;
  dropShadow?: boolean;
  enterDelayMs?: number;
  highContrast?: boolean;
  leaveDelayMs?: number;
  wrapperClasses?: string;
}

/**
 * Zero-reflow Carbon IconButton: renders exact `.cds--btn--icon-only` button
 * with `aria-label` + native `title`, skipping Carbon `<Tooltip>`/`<Popover>`
 * mount-time `getComputedStyle('--cds-popover-offset')` style flushes.
 */
export const FastIconButton = forwardRef<HTMLButtonElement, FastIconButtonProps>(function FastIconButton(
  {
    label,
    kind = 'primary',
    size = 'lg',
    isSelected,
    className,
    disabled,
    type = 'button',
    title,
    children,
    align: _align,
    autoAlign: _autoAlign,
    badgeCount: _badgeCount,
    closeOnActivation: _coa,
    defaultOpen: _do,
    dropShadow: _ds,
    enterDelayMs: _ed,
    highContrast: _hc,
    leaveDelayMs: _ld,
    wrapperClasses: _wc,
    ...rest
  },
  ref,
) {
  const cls = [
    'cds--btn',
    `cds--btn--${size}`,
    `cds--layout--size-${size}`,
    `cds--btn--${kind}`,
    'cds--btn--icon-only',
    disabled ? 'cds--btn--disabled' : '',
    isSelected ? 'cds--btn--selected' : '',
    className ?? '',
  ]
    .filter(Boolean)
    .join(' ');
  return (
    <button
      ref={ref}
      type={type}
      disabled={disabled}
      className={cls}
      aria-label={rest['aria-label'] ?? label}
      title={title ?? label}
      {...rest}
    >
      {children}
    </button>
  );
});

export interface FastHeaderGlobalActionProps extends ButtonHTMLAttributes<HTMLButtonElement> {
  isActive?: boolean;
  tooltipAlignment?: 'start' | 'center' | 'end';
  tooltipDropShadow?: boolean;
  tooltipHighContrast?: boolean;
  children: ReactNode;
}

/**
 * Zero-reflow Carbon HeaderGlobalAction: renders exact `.cds--header__action`
 * markup without Carbon `<Button hasIconOnly>` / `<Popover>` mount-time
 * `getComputedStyle('--cds-popover-offset')` style recalculations.
 */
export const FastHeaderGlobalAction = forwardRef<HTMLButtonElement, FastHeaderGlobalActionProps>(
  function FastHeaderGlobalAction(
    {
      'aria-label': ariaLabel,
      className,
      isActive,
      title,
      type = 'button',
      children,
      tooltipAlignment: _ta,
      tooltipDropShadow: _td,
      tooltipHighContrast: _thc,
      ...rest
    },
    ref,
  ) {
    const cls = [
      'cds--header__action',
      isActive ? 'cds--header__action--active' : '',
      'cds--btn',
      'cds--btn--lg',
      'cds--layout--size-lg',
      'cds--btn--ghost',
      'cds--btn--icon-only',
      className ?? '',
    ]
      .filter(Boolean)
      .join(' ');
    return (
      <button
        ref={ref}
        type={type}
        className={cls}
        aria-label={ariaLabel}
        title={title ?? ariaLabel}
        {...rest}
      >
        {children}
      </button>
    );
  },
);

export interface FastOperationalTagProps extends Omit<ButtonHTMLAttributes<HTMLButtonElement>, 'type'> {
  text: string;
  type?: string;
  size?: 'sm' | 'md' | 'lg';
}

/**
 * Zero-reflow Carbon OperationalTag: renders exact `.cds--tag--operational`
 * markup without Carbon's Tag/Popover mount-time reflow probes.
 */
export const FastOperationalTag = forwardRef<HTMLButtonElement, FastOperationalTagProps>(
  function FastOperationalTag(
    { text, type = 'cool-gray', size = 'md', className, disabled, title, onClick, ...rest },
    ref,
  ) {
    const cls = [
      'cds--tag',
      'cds--tag--operational',
      `cds--tag--${size}`,
      `cds--layout--size-${size}`,
      type ? `cds--tag--${type}` : '',
      disabled ? 'cds--tag--disabled' : '',
      className ?? '',
    ]
      .filter(Boolean)
      .join(' ');
    return (
      <button
        ref={ref}
        type="button"
        disabled={disabled}
        className={cls}
        title={title ?? text}
        onClick={onClick}
        {...rest}
      >
        <span className="cds--tag__label" title={title ?? text}>
          {text}
        </span>
      </button>
    );
  },
);

export interface FastTabsProps {
  selectedIndex: number;
  onChange: (next: { selectedIndex: number }) => void;
  ariaLabel: string;
  tabs: readonly ReactNode[];
  size?: 'sm' | 'md' | 'lg';
  contained?: boolean;
  tabTestIds?: readonly (string | undefined)[];
}

/**
 * Zero-reflow Carbon Tabs for compact non-scrolling tab bars: renders exact
 * `.cds--tabs` markup + ARIA keyboard nav without Carbon's `scrollWidth > clientWidth` reflow.
 */
export function FastTabs({ selectedIndex, onChange, ariaLabel, tabs, size = 'md', contained = false, tabTestIds }: FastTabsProps) {
  return (
    <div className={`cds--tabs cds--tabs--${size} cds--layout--size-${size}${contained ? ' cds--tabs--contained' : ''}`}>
      <div role="tablist" aria-label={ariaLabel} className="cds--tab--list">
        {tabs.map((label, idx) => {
          const selected = idx === selectedIndex;
          return (
            <button
              key={idx}
              type="button"
              role="tab"
              data-testid={tabTestIds?.[idx]}
              aria-selected={selected}
              tabIndex={selected ? 0 : -1}
              className={`cds--tabs__nav-item cds--tabs__nav-link${selected ? ' cds--tabs__nav-item--selected' : ''}`}
              onClick={() => { if (!selected) onChange({ selectedIndex: idx }); }}
              onKeyDown={(e) => {
                if (e.key === 'ArrowRight') { e.preventDefault(); onChange({ selectedIndex: (idx + 1) % tabs.length }); }
                else if (e.key === 'ArrowLeft') { e.preventDefault(); onChange({ selectedIndex: (idx - 1 + tabs.length) % tabs.length }); }
              }}
            >
              <div className="cds--tabs__nav-item-label-wrapper">
                <span className="cds--tabs__nav-item-label">{label}</span>
              </div>
            </button>
          );
        })}
      </div>
    </div>
  );
}

export interface FastCodeSnippetProps {
  type?: 'single' | 'multi' | 'inline';
  children?: ReactNode;
  copyText?: string;
  feedback?: string;
  feedbackTimeout?: number;
  copyButtonDescription?: string;
  wrapText?: boolean;
  hideCopyButton?: boolean;
  className?: string;
  'aria-label'?: string;
}

/**
 * Zero-reflow Carbon CodeSnippet: renders exact `.cds--snippet` DOM & copy button
 * without Carbon's `useResizeObserver` / `getBoundingClientRect` / `<Tooltip>` overhead.
 */
export function FastCodeSnippet({
  type = 'single',
  children,
  copyText,
  feedback = 'Copied',
  feedbackTimeout = 2000,
  copyButtonDescription = 'Copy to clipboard',
  wrapText = false,
  hideCopyButton = false,
  className,
  'aria-label': ariaLabel = 'Copy to clipboard',
}: FastCodeSnippetProps) {
  const codeRef = useRef<HTMLElement | null>(null);
  const timerRef = useRef<number | null>(null);
  const [copied, setCopied] = useState(false);

  useEffect(() => () => {
    if (timerRef.current !== null) window.clearTimeout(timerRef.current);
  }, []);

  const handleCopy = () => {
    const text = copyText ?? codeRef.current?.textContent ?? '';
    const done = () => {
      setCopied(true);
      if (timerRef.current !== null) window.clearTimeout(timerRef.current);
      timerRef.current = window.setTimeout(() => {
        timerRef.current = null;
        setCopied(false);
      }, feedbackTimeout);
    };
    if (typeof navigator !== 'undefined' && navigator.clipboard?.writeText) {
      void navigator.clipboard.writeText(text).then(done, () => {
        try {
          const ta = document.createElement('textarea');
          ta.value = text;
          ta.setAttribute('readonly', '');
          ta.style.position = 'fixed';
          ta.style.opacity = '0';
          document.body.appendChild(ta);
          ta.select();
          document.execCommand('copy');
          ta.remove();
          done();
        } catch {
          done();
        }
      });
    } else if (typeof document !== 'undefined') {
      try {
        const ta = document.createElement('textarea');
        ta.value = text;
        ta.setAttribute('readonly', '');
        ta.style.position = 'fixed';
        ta.style.opacity = '0';
        document.body.appendChild(ta);
        ta.select();
        document.execCommand('copy');
        ta.remove();
      } catch { /* ignore */ }
      done();
    }
  };

  const cls = [
    'cds--snippet',
    `cds--snippet--${type}`,
    wrapText ? 'cds--snippet--wraptext' : '',
    hideCopyButton ? 'cds--snippet--no-copy' : '',
    className ?? '',
  ]
    .filter(Boolean)
    .join(' ');

  if (type === 'inline') {
    return (
      <span className={cls}>
        <code ref={codeRef}>{children}</code>
      </span>
    );
  }

  const isMulti = type === 'multi';
  const copyBtnSize = isMulti ? 'sm' : 'md';
  return (
    <div className={cls}>
      <div
        className="cds--snippet-container"
        role={!isMulti ? 'textbox' : undefined}
        tabIndex={!isMulti ? 0 : undefined}
        aria-label={!isMulti ? ariaLabel : undefined}
        aria-readonly={!isMulti ? true : undefined}
      >
        <pre
          role={isMulti ? 'textbox' : undefined}
          tabIndex={isMulti ? 0 : undefined}
          aria-label={isMulti ? ariaLabel : undefined}
          aria-readonly={isMulti ? true : undefined}
          aria-multiline={isMulti ? true : undefined}
        >
          <code ref={codeRef}>{children}</code>
        </pre>
      </div>
      {!hideCopyButton && (
        <button
          type="button"
          className={`cds--copy-btn cds--btn cds--btn--${copyBtnSize} cds--layout--size-${copyBtnSize} cds--btn--ghost cds--btn--icon-only cb-fast-copy-btn${copied ? ' is-copied' : ''}`}
          aria-label={copied ? feedback : copyButtonDescription}
          title={copied ? feedback : copyButtonDescription}
          onClick={handleCopy}
        >
          {copied ? <Checkmark size={16} aria-hidden="true" /> : <Copy size={16} aria-hidden="true" />}
          {copied && (
            <span className="cb-copy-feedback" role="status">
              {feedback}
            </span>
          )}
        </button>
      )}
    </div>
  );
}
