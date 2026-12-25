import type { ComponentType, JSX, MouseEvent, ReactNode } from 'react';
import { Breadcrumb, BreadcrumbItem, Button } from '@carbon/react';
import { preview__PageHeader } from '@carbon/ibm-products';
import '../lib/carbonSetup';
import '../styles/carbon-page-header.scss';
import { FastTag } from './FastCarbon';

export interface StudioPageHeaderBreadcrumb {
  key: string;
  label: string;
  href?: string;
  isCurrentPage?: boolean;
  onClick?: (e: MouseEvent<HTMLElement>) => void;
}

export interface StudioPageHeaderTag {
  label: string;
  type?: string;
  size?: 'sm' | 'md' | 'lg';
}

export interface StudioPageHeaderAction {
  key: string;
  label: string;
  kind?: 'primary' | 'secondary' | 'tertiary' | 'ghost' | 'danger';
  renderIcon?: ComponentType<{ size?: number; 'aria-hidden'?: boolean | 'true' | 'false' }>;
  disabled?: boolean;
  title?: string;
  onClick?: () => void;
}

export interface StudioPageHeaderProps {
  breadcrumbs?: readonly StudioPageHeaderBreadcrumb[];
  breadcrumbAriaLabel?: string;
  title: ReactNode;
  subtitle?: ReactNode;
  tags?: readonly StudioPageHeaderTag[];
  pageActions?: readonly StudioPageHeaderAction[];
  className?: string;
}

/**
 * Shared Carbon page header built on `@carbon/ibm-products` `preview__PageHeader`
 * to avoid deprecated legacy `PageHeader` (`TagSet` and `useWindowResize`).
 */
export function StudioPageHeader({
  breadcrumbs,
  breadcrumbAriaLabel,
  title,
  subtitle,
  tags,
  pageActions,
  className,
}: StudioPageHeaderProps): JSX.Element {
  return (
    <preview__PageHeader.Root
      className={className ? `cb-page-header ${className}` : 'cb-page-header'}
      fullWidthGrid
    >
      {breadcrumbs && breadcrumbs.length > 0 && (
        <preview__PageHeader.BreadcrumbBar border>
          <Breadcrumb noTrailingSlash aria-label={breadcrumbAriaLabel}>
            {breadcrumbs.map((crumb) => (
              <BreadcrumbItem
                key={crumb.key}
                href={crumb.isCurrentPage ? undefined : crumb.href}
                isCurrentPage={crumb.isCurrentPage}
                onClick={crumb.onClick}
              >
                {crumb.label}
              </BreadcrumbItem>
            ))}
          </Breadcrumb>
        </preview__PageHeader.BreadcrumbBar>
      )}
      <preview__PageHeader.Content
        title={title}
        contextualActions={
          tags && tags.length > 0 ? (
            <div className="cb-inline-flex">
              {tags.map((tag) => (
                <FastTag key={tag.label} type={tag.type} size={tag.size ?? 'sm'}>
                  {tag.label}
                </FastTag>
              ))}
            </div>
          ) : undefined
        }
        pageActions={
          pageActions && pageActions.length > 0 ? (
            <div className="cb-page-header-actions">
              {pageActions.map((action) => (
                <Button
                  key={action.key}
                  kind={action.kind ?? 'primary'}
                  size="md"
                  renderIcon={action.renderIcon}
                  disabled={action.disabled}
                  title={action.title}
                  onClick={action.onClick}
                >
                  {action.label}
                </Button>
              ))}
            </div>
          ) : undefined
        }
      >
        {subtitle ? (
          <preview__PageHeader.ContentText className="cb-page-header-subtitle">
            {subtitle}
          </preview__PageHeader.ContentText>
        ) : undefined}
      </preview__PageHeader.Content>
    </preview__PageHeader.Root>
  );
}
