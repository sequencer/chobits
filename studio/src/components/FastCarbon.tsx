import { forwardRef, type ButtonHTMLAttributes, type ComponentType, type HTMLAttributes, type ReactNode } from 'react';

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
      'cds--btn--primary',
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

export interface FastTabsProps {
  selectedIndex: number;
  onChange: (next: { selectedIndex: number }) => void;
  ariaLabel: string;
  tabs: readonly ReactNode[];
  size?: 'sm' | 'md' | 'lg';
}

/**
 * Zero-reflow Carbon Tabs for compact non-scrolling tab bars: renders exact
 * `.cds--tabs` markup + ARIA keyboard nav without Carbon's `scrollWidth > clientWidth` reflow.
 */
export function FastTabs({ selectedIndex, onChange, ariaLabel, tabs, size = 'md' }: FastTabsProps) {
  return (
    <div className={`cds--tabs cds--tabs--${size} cds--layout--size-${size}`}>
      <div role="tablist" aria-label={ariaLabel} className="cds--tab--list">
        {tabs.map((label, idx) => {
          const selected = idx === selectedIndex;
          return (
            <button
              key={idx}
              type="button"
              role="tab"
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
