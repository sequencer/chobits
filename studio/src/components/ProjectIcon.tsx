import type { ComponentType, JSX } from 'react';
import {
  Archive,
  Book,
  Bookmark,
  Chip,
  Code,
  Debug,
  Fire,
  Folder,
  FolderDetails,
  FolderOpen,
  MagicWand,
  Security,
  Star,
  Terminal,
} from '@carbon/icons-react';
import type { Project, ProjectColorKey, ProjectIconKey } from '../types/models';

export type CarbonIconComponent = ComponentType<{
  size?: number;
  className?: string;
  'aria-hidden'?: boolean | 'true' | 'false';
}>;

export const PROJECT_ICON_OPTIONS: readonly {
  key: ProjectIconKey;
  Icon: CarbonIconComponent;
}[] = [
  { key: 'folder', Icon: Folder },
  { key: 'star', Icon: Star },
  { key: 'bookmark', Icon: Bookmark },
  { key: 'cpu', Icon: Chip },
  { key: 'terminal', Icon: Terminal },
  { key: 'code', Icon: Code },
  { key: 'bug', Icon: Debug },
  { key: 'shield', Icon: Security },
  { key: 'archive', Icon: Archive },
  { key: 'book', Icon: Book },
  { key: 'flame', Icon: Fire },
  { key: 'sparkles', Icon: MagicWand },
];

export const PROJECT_COLOR_OPTIONS: readonly (ProjectColorKey | null)[] = [
  null,
  'blue',
  'cyan',
  'purple',
  'magenta',
  'red',
  'amber',
  'green',
  'teal',
];

const VALID_COLOR_KEYS: ReadonlySet<string> = new Set<ProjectColorKey>([
  'blue',
  'cyan',
  'purple',
  'magenta',
  'red',
  'amber',
  'green',
  'teal',
]);

const LEGACY_HEX_TO_COLOR_KEY: Record<string, ProjectColorKey> = {
  '#0f62fe': 'blue',
  '#3b82f6': 'blue',
  '#4589ff': 'cyan',
  '#8a3ffc': 'purple',
  '#a855f7': 'purple',
  '#d02670': 'magenta',
  '#da1e28': 'red',
  '#ef4444': 'red',
  '#f1c21b': 'amber',
  '#f59e0b': 'amber',
  '#24a148': 'green',
  '#10b981': 'green',
  '#009d9a': 'teal',
};

export function resolveProjectColorKey(color?: string | null): ProjectColorKey | undefined {
  if (!color) return undefined;
  const norm = color.trim().toLowerCase();
  if (VALID_COLOR_KEYS.has(norm)) {
    return norm as ProjectColorKey;
  }
  return LEGACY_HEX_TO_COLOR_KEY[norm];
}

export function resolveProjectCarbonIcon(
  icon?: ProjectIconKey | string | null,
  options?: { isExpanded?: boolean; fallbackDetails?: boolean },
): CarbonIconComponent {
  const cleanIcon = icon?.trim() || '';
  if (!cleanIcon) {
    if (options?.isExpanded) return FolderOpen;
    if (options?.fallbackDetails) return FolderDetails;
    return Folder;
  }
  if (cleanIcon === 'folder' && options?.isExpanded) {
    return FolderOpen;
  }
  return PROJECT_ICON_OPTIONS.find((opt) => opt.key === cleanIcon)?.Icon ?? Folder;
}

export interface ProjectIconProps {
  icon?: ProjectIconKey | string | null;
  color?: ProjectColorKey | string | null;
  isExpanded?: boolean;
  fallbackDetails?: boolean;
  size?: number;
  className?: string;
}

export function ProjectIcon({
  icon,
  color,
  isExpanded = false,
  fallbackDetails = false,
  size = 16,
  className,
}: ProjectIconProps): JSX.Element {
  const IconComp = resolveProjectCarbonIcon(icon, { isExpanded, fallbackDetails });
  const colorKey = resolveProjectColorKey(color);
  const cls = [
    'cb-project-icon',
    colorKey ? `cb-proj-color--${colorKey}` : undefined,
    className,
  ]
    .filter(Boolean)
    .join(' ');

  return <IconComp size={size} className={cls} aria-hidden="true" />;
}

export interface ProjectIconBadgeProps {
  project: Pick<Project, 'name' | 'icon' | 'color'>;
  size?: 'sm' | 'lg';
  className?: string;
}

export function ProjectIconBadge({
  project,
  size = 'sm',
  className,
}: ProjectIconBadgeProps): JSX.Element {
  const cls = ['cb-project-icon-badge', `is-${size}`, className]
    .filter(Boolean)
    .join(' ');

  return (
    <span className={cls} title={project.name} aria-hidden="true">
      <ProjectIcon
        icon={project.icon}
        color={project.color}
        size={size === 'lg' ? 20 : 16}
        fallbackDetails
      />
    </span>
  );
}

export interface ProjectIconStylePickerProps {
  icon?: ProjectIconKey | null;
  color?: ProjectColorKey | string | null;
  onSelectIcon: (icon: ProjectIconKey) => void;
  onSelectColor: (color: ProjectColorKey | null) => void;
  iconLabel: string;
  colorLabel: string;
  defaultColorLabel: string;
  className?: string;
  dataPickerId?: string;
}

export function ProjectIconStylePicker({
  icon,
  color,
  onSelectIcon,
  onSelectColor,
  iconLabel,
  colorLabel,
  defaultColorLabel,
  className,
  dataPickerId,
}: ProjectIconStylePickerProps): JSX.Element {
  const activeIcon: ProjectIconKey = icon ?? 'folder';
  const activeColor = resolveProjectColorKey(color) ?? null;
  const rootCls = ['cb-proj-style-picker', className].filter(Boolean).join(' ');

  return (
    <div className={rootCls} data-project-style-picker={dataPickerId}>
      <div className="cb-proj-picker-label">{iconLabel}</div>
      <div className="cb-proj-icon-grid">
        {PROJECT_ICON_OPTIONS.map(({ key, Icon }) => {
          const selected = activeIcon === key;
          const btnCls = [
            'cb-proj-icon-btn',
            selected ? 'is-selected' : undefined,
            activeColor ? `cb-proj-color--${activeColor}` : undefined,
          ]
            .filter(Boolean)
            .join(' ');
          return (
            <button
              key={key}
              type="button"
              data-project-icon-opt={key}
              aria-label={key}
              aria-pressed={selected}
              className={btnCls}
              onClick={() => onSelectIcon(key)}
            >
              <Icon size={16} aria-hidden="true" />
            </button>
          );
        })}
      </div>

      <div className="cb-proj-picker-label">{colorLabel}</div>
      <div className="cb-proj-color-list">
        {PROJECT_COLOR_OPTIONS.map((colorOpt) => {
          const selected = activeColor === colorOpt;
          const swatchName = colorOpt ?? defaultColorLabel;
          const swatchCls = [
            'cb-proj-color-swatch',
            `cb-proj-swatch--${colorOpt ?? 'default'}`,
            selected ? 'is-selected' : undefined,
          ]
            .filter(Boolean)
            .join(' ');
          return (
            <button
              key={colorOpt ?? 'default'}
              type="button"
              data-project-color-opt={colorOpt ?? 'default'}
              title={swatchName}
              aria-label={swatchName}
              aria-pressed={selected}
              className={swatchCls}
              onClick={() => onSelectColor(colorOpt)}
            />
          );
        })}
      </div>
    </div>
  );
}
