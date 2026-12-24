import { memo, type ComponentType, type JSX } from 'react';
import {
  Archive, Book, Bookmark, Chip, Code, Debug, Fire, Folder, FolderDetails,
  FolderOpen, MagicWand, Security, Star, Terminal,
} from '@carbon/icons-react';
import type { Project, ProjectColorKey, ProjectIconKey } from '../types/models';

export type CarbonIconComponent = ComponentType<{
  size?: number;
  className?: string;
  'aria-hidden'?: boolean | 'true' | 'false';
}>;

const ICON_BY_KEY: Record<ProjectIconKey, CarbonIconComponent> = {
  folder: Folder, star: Star, bookmark: Bookmark, cpu: Chip, terminal: Terminal, code: Code,
  bug: Debug, shield: Security, archive: Archive, book: Book, flame: Fire, sparkles: MagicWand,
};

export const PROJECT_ICON_OPTIONS: readonly { key: ProjectIconKey; Icon: CarbonIconComponent }[] = (
  Object.entries(ICON_BY_KEY) as [ProjectIconKey, CarbonIconComponent][]
).map(([key, Icon]) => ({ key, Icon }));

export const PROJECT_COLOR_OPTIONS: readonly (ProjectColorKey | null)[] = [
  null, 'blue', 'cyan', 'purple', 'magenta', 'red', 'amber', 'green', 'teal',
];

const COLOR_KEY_MAP: Record<string, ProjectColorKey> = {
  blue: 'blue', cyan: 'cyan', purple: 'purple', magenta: 'magenta',
  red: 'red', amber: 'amber', green: 'green', teal: 'teal',
  '#0f62fe': 'blue', '#3b82f6': 'blue', '#4589ff': 'cyan', '#8a3ffc': 'purple',
  '#a855f7': 'purple', '#d02670': 'magenta', '#da1e28': 'red', '#ef4444': 'red',
  '#f1c21b': 'amber', '#f59e0b': 'amber', '#24a148': 'green', '#10b981': 'green', '#009d9a': 'teal',
};

const cx = (...parts: (string | false | null | undefined)[]) => parts.filter(Boolean).join(' ');

export function resolveProjectColorKey(color?: string | null): ProjectColorKey | undefined {
  return color ? COLOR_KEY_MAP[color.trim().toLowerCase()] : undefined;
}

export function resolveProjectCarbonIcon(
  icon?: ProjectIconKey | string | null,
  options?: { isExpanded?: boolean; fallbackDetails?: boolean },
): CarbonIconComponent {
  const clean = icon?.trim() || '';
  if (!clean) return options?.isExpanded ? FolderOpen : options?.fallbackDetails ? FolderDetails : Folder;
  if (clean === 'folder' && options?.isExpanded) return FolderOpen;
  return ICON_BY_KEY[clean as ProjectIconKey] ?? Folder;
}

export interface ProjectIconProps {
  icon?: ProjectIconKey | string | null;
  color?: ProjectColorKey | string | null;
  isExpanded?: boolean;
  fallbackDetails?: boolean;
  size?: number;
  className?: string;
}

export const ProjectIcon = memo(function ProjectIcon({
  icon, color, isExpanded = false, fallbackDetails = false, size = 16, className,
}: ProjectIconProps): JSX.Element {
  const IconComp = resolveProjectCarbonIcon(icon, { isExpanded, fallbackDetails });
  const colorKey = resolveProjectColorKey(color);
  return <IconComp size={size} className={cx('cb-project-icon', colorKey && `cb-proj-color--${colorKey}`, className)} aria-hidden="true" />;
});

export interface ProjectIconBadgeProps {
  project: Pick<Project, 'name' | 'icon' | 'color'>;
  size?: 'sm' | 'lg';
  className?: string;
}

export const ProjectIconBadge = memo(function ProjectIconBadge({
  project, size = 'sm', className,
}: ProjectIconBadgeProps): JSX.Element {
  return (
    <span className={cx('cb-project-icon-badge', `is-${size}`, className)} title={project.name} aria-hidden="true">
      <ProjectIcon icon={project.icon} color={project.color} size={size === 'lg' ? 20 : 16} fallbackDetails />
    </span>
  );
});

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

export const ProjectIconStylePicker = memo(function ProjectIconStylePicker({
  icon, color, onSelectIcon, onSelectColor, iconLabel, colorLabel, defaultColorLabel, className, dataPickerId,
}: ProjectIconStylePickerProps): JSX.Element {
  const activeIcon: ProjectIconKey = icon ?? 'folder';
  const activeColor = resolveProjectColorKey(color) ?? null;

  return (
    <div className={cx('cb-proj-style-picker', className)} data-project-style-picker={dataPickerId}>
      <div className="cb-proj-picker-label">{iconLabel}</div>
      <div className="cb-proj-icon-grid">
        {PROJECT_ICON_OPTIONS.map(({ key, Icon }) => (
          <button
            key={key}
            type="button"
            data-project-icon-opt={key}
            aria-label={key}
            aria-pressed={activeIcon === key}
            className={cx('cb-proj-icon-btn', activeIcon === key && 'is-selected', activeColor && `cb-proj-color--${activeColor}`)}
            onClick={() => onSelectIcon(key)}
          >
            <Icon size={16} aria-hidden="true" />
          </button>
        ))}
      </div>

      <div className="cb-proj-picker-label">{colorLabel}</div>
      <div className="cb-proj-color-list">
        {PROJECT_COLOR_OPTIONS.map((colorOpt) => {
          const swatchName = colorOpt ?? defaultColorLabel;
          const optKey = colorOpt ?? 'default';
          return (
            <button
              key={optKey}
              type="button"
              data-project-color-opt={optKey}
              title={swatchName}
              aria-label={swatchName}
              aria-pressed={activeColor === colorOpt}
              className={cx('cb-proj-color-swatch', `cb-proj-swatch--${optKey}`, activeColor === colorOpt && 'is-selected')}
              onClick={() => onSelectColor(colorOpt)}
            />
          );
        })}
      </div>
    </div>
  );
});
