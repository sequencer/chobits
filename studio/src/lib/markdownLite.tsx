import { Fragment, useContext, type ReactNode } from 'react';
import { StudioContext } from '../api/studioContext';
import { isDeletedSentinelAddress } from '../api/wakePlan';
import { Avatar } from '../components/Avatar';
import { IdentityBadge } from '../components/IdentityBadge';
import { ShikiCodeBlock } from '../components/ShikiCodeBlock';
import type { Attachment, Identity } from '../types/models';
import { parseChobitsBlobUri, resolveBlobHttpUrl, resolveMarkdownImageSrc } from './blobUri';
import {
  DELETED_ACCOUNT_LABEL,
  formatVisibleName,
  resolveUniqueBareMention,
  stripAddressUuids,
} from './identityPrettifier';
import { parseStructuredQuoteHeader } from './threadStream';

export interface MarkdownBodyProps {
  text: string;
  attachments?: readonly Attachment[];
  onOpenFile?: (path: string) => void;
  onJumpSeq?: (seq: number) => void;
  onOpenChain?: (seq: number) => void;
  openChainLabel?: string;
}

const HEADING_RE = /^(#{1,6})\s+(.+)$/;
const HR_RE = /^(?:-{3,}|\*{3,}|_{3,})\s*$/;
const UL_RE = /^\s*[-*]\s+/;
const OL_RE = /^\s*\d+\.\s+/;
const BQ_RE = /^>(?:\s|$)/;
const TABLE_SEP_RE = /^\s*\|?(?:\s*:?-{3,}:?\s*\|)+\s*(?::?-{3,}:?\s*\|?)?\s*$/;

interface InlineFlags {
  bold: boolean;
  italic: boolean;
  strike: boolean;
}

const MENTION_LOCAL_PART = '[A-Za-z0-9_-]+(?:\\.[A-Za-z0-9_-]+)*';
const MENTION_SITE_PART = '[A-Za-z0-9_-]+(?:\\.[A-Za-z0-9_-]+)*';
const HEX_UUID_PART = '[0-9a-fA-F]{6,}(?:-[0-9a-fA-F]{4,}){0,4}';

function buildInlinePattern(flags: InlineFlags): RegExp {
  const parts: string[] = ['`(?<inlineCode>[^`]+)`'];
  if (flags.bold) {
    parts.push('\\*\\*(?<bold>[^*]+)\\*\\*');
  }
  if (flags.strike) {
    parts.push('~~(?<strike>(?:[^~]|~(?!~))+)~~');
  }
  if (flags.italic) {
    parts.push('\\*(?<italic>[^\\s*](?:[^*]*?[^\\s*])?)\\*');
  }
  parts.push(
    '!\\[(?<imgAlt>[^\\]]*)\\]\\((?<imgSrc>[^\\s)]+)(?:\\s+"(?<imgTitle>[^"]*)")?\\)',
    '\\[(?<linkText>[^\\]]+)\\]\\((?<linkUrl>(?:https?:\\/\\/|mailto:|chobits-blob:\\/\\/)[^\\s)]+)\\)',
    'chobits-blob:\\/\\/sha256\\/(?<blobBareSha>[0-9a-f]{64})\\/(?<blobBareName>[^\\s)]+)',
    'chobits-file:\\/\\/(?<fileRaw>[A-Za-z0-9._/\\-]+)',
    `(?<![A-Za-z0-9._~@-])@(?<mention>${MENTION_LOCAL_PART}(?:~[A-Za-z0-9._-]+)?@${MENTION_SITE_PART}(?:~[A-Za-z0-9._-]+)?)`,
    `(?<![A-Za-z0-9._~@-])@(?<uuidMention>${MENTION_LOCAL_PART}~${HEX_UUID_PART})(?![A-Za-z0-9_~@-])`,
    `(?<![A-Za-z0-9._~@-])@(?<bareMention>${MENTION_LOCAL_PART})(?![A-Za-z0-9_~@-])`,
    '(?<seqPrefix>^|[\\s(])#(?<seqNum>\\d+)\\b',
  );
  return new RegExp(parts.join('|'), 'g');
}

function renderMentionNode(
  rawAddress: string,
  key: string,
  hasStudio: boolean,
): ReactNode {
  if (hasStudio) {
    return <IdentityBadge key={key} asMentionChip address={rawAddress} />;
  }
  if (isDeletedSentinelAddress(rawAddress)) {
    return (
      <span key={key} className="gl-id gl-mention-chip is-deleted">
        <span className="id-name">{DELETED_ACCOUNT_LABEL}</span>
      </span>
    );
  }
  return (
    <span key={key} className="gl-id gl-mention-chip">
      <span className="id-at">@</span>
      <span className="id-name">{formatVisibleName(rawAddress)}</span>
    </span>
  );
}

function renderInline(
  text: string,
  keyPrefix: string,
  identities: readonly Identity[],
  hasStudio: boolean,
  onOpenFile?: (path: string) => void,
  onJumpSeq?: (seq: number) => void,
  allowedBlobShas?: ReadonlySet<string>,
  flags: InlineFlags = { bold: true, italic: true, strike: true },
): ReactNode[] {
  const pattern = buildInlinePattern(flags);
  const nodes: ReactNode[] = [];
  let lastIndex = 0;
  let tokenIdx = 0;

  let match: RegExpExecArray | null;
  while ((match = pattern.exec(text)) !== null) {
    if (match.index > lastIndex) {
      nodes.push(stripAddressUuids(text.slice(lastIndex, match.index)));
    }

    const tokenKey = `${keyPrefix}-t-${tokenIdx++}`;
    const groups = match.groups ?? {};

    if (groups.inlineCode !== undefined) {
      nodes.push(
        <code key={tokenKey} className="md-inline-code">
          {stripAddressUuids(groups.inlineCode)}
        </code>,
      );
    } else if (groups.bold !== undefined) {
      nodes.push(
        <strong key={tokenKey}>
          {renderInline(
            groups.bold,
            tokenKey,
            identities,
            hasStudio,
            onOpenFile,
            onJumpSeq,
            allowedBlobShas,
            {
              ...flags,
              bold: false,
            },
          )}
        </strong>,
      );
    } else if (groups.strike !== undefined) {
      nodes.push(
        <del key={tokenKey}>
          {renderInline(
            groups.strike,
            tokenKey,
            identities,
            hasStudio,
            onOpenFile,
            onJumpSeq,
            allowedBlobShas,
            {
              ...flags,
              strike: false,
            },
          )}
        </del>,
      );
    } else if (groups.italic !== undefined) {
      nodes.push(
        <em key={tokenKey}>
          {renderInline(
            groups.italic,
            tokenKey,
            identities,
            hasStudio,
            onOpenFile,
            onJumpSeq,
            allowedBlobShas,
            {
              ...flags,
              italic: false,
            },
          )}
        </em>,
      );
    } else if (groups.imgSrc !== undefined) {
      const alt = stripAddressUuids(groups.imgAlt ?? '');
      const resolved = resolveMarkdownImageSrc(groups.imgSrc, allowedBlobShas);
      if (resolved) {
        const titleText = groups.imgTitle ? stripAddressUuids(groups.imgTitle) : undefined;
        nodes.push(
          <a
            key={tokenKey}
            href={resolved.src}
            target="_blank"
            rel="noreferrer"
            className="md-image-link"
            title={titleText || alt || undefined}
          >
            <img
              src={resolved.src}
              alt={alt}
              title={titleText}
              className="md-image"
              loading="lazy"
              referrerPolicy={resolved.isExternal ? 'no-referrer' : undefined}
            />
          </a>,
        );
      } else {
        nodes.push(stripAddressUuids(match[0]));
      }
    } else if (groups.linkText !== undefined && groups.linkUrl !== undefined) {
      if (groups.linkUrl.startsWith('chobits-blob://')) {
        const blobUrl = resolveBlobHttpUrl(groups.linkUrl, allowedBlobShas);
        if (blobUrl) {
          nodes.push(
            <a key={tokenKey} href={blobUrl} target="_blank" rel="noreferrer">
              {stripAddressUuids(groups.linkText)}
            </a>,
          );
        } else {
          nodes.push(stripAddressUuids(match[0]));
        }
      } else {
        nodes.push(
          <a key={tokenKey} href={groups.linkUrl} target="_blank" rel="noreferrer">
            {stripAddressUuids(groups.linkText)}
          </a>,
        );
      }
    } else if (groups.blobBareSha !== undefined && groups.blobBareName !== undefined) {
      const blobName = groups.blobBareName.replace(/[.,:;]+$/, '');
      const trailing = groups.blobBareName.slice(blobName.length);
      const rawUri = `chobits-blob://sha256/${groups.blobBareSha}/${blobName}`;
      const blobUrl = blobName ? resolveBlobHttpUrl(rawUri, allowedBlobShas) : null;
      if (blobUrl) {
        nodes.push(
          <a
            key={tokenKey}
            href={blobUrl}
            target="_blank"
            rel="noreferrer"
            className="gl-att-chip is-clickable"
            title={blobName}
          >
            <code className="mono">{rawUri}</code>
          </a>,
        );
      } else {
        nodes.push(rawUri);
      }
      if (trailing) {
        nodes.push(trailing);
      }
    } else if (groups.fileRaw !== undefined) {
      const filePath = groups.fileRaw.replace(/[.,:;]+$/, '');
      const trailing = groups.fileRaw.slice(filePath.length);
      if (filePath) {
        nodes.push(
          <button
            key={tokenKey}
            type="button"
            className="gl-att-chip is-clickable"
            onClick={() => onOpenFile?.(filePath)}
            title={`Open ${filePath} in Studio Editor`}
          >
            <code className="mono">chobits-file://{filePath}</code>
          </button>,
        );
      } else {
        nodes.push(`chobits-file://${groups.fileRaw}`);
      }
      if (trailing) {
        nodes.push(trailing);
      }
    } else if (groups.mention !== undefined) {
      nodes.push(renderMentionNode(groups.mention, tokenKey, hasStudio));
    } else if (groups.uuidMention !== undefined) {
      nodes.push(renderMentionNode(groups.uuidMention, tokenKey, hasStudio));
    } else if (groups.bareMention !== undefined) {
      const resolved = resolveUniqueBareMention(groups.bareMention, identities);
      if (resolved) {
        nodes.push(renderMentionNode(resolved.address, tokenKey, hasStudio));
      } else {
        nodes.push(`@${groups.bareMention}`);
      }
    } else if (groups.seqNum !== undefined) {
      const seqNum = Number(groups.seqNum);
      if (groups.seqPrefix) {
        nodes.push(groups.seqPrefix);
      }
      nodes.push(
        <a
          key={tokenKey}
          href={`#post-${seqNum}`}
          onClick={(e) => {
            if (onJumpSeq) {
              e.preventDefault();
              onJumpSeq(seqNum);
            }
          }}
        >
          #{seqNum}
        </a>,
      );
    }

    lastIndex = pattern.lastIndex;
  }

  if (lastIndex < text.length) {
    nodes.push(stripAddressUuids(text.slice(lastIndex)));
  }

  return nodes;
}

function splitTableCells(row: string): string[] {
  const trimmed = row.trim();
  const stripped = trimmed.replace(/^\|/, '').replace(/\|$/, '');
  return stripped.split('|').map((cell) => cell.trim());
}

function isTableStart(lines: string[], idx: number): boolean {
  const header = lines[idx];
  const separator = lines[idx + 1];
  if (!header || !separator) return false;
  if (!header.includes('|')) return false;
  return TABLE_SEP_RE.test(separator);
}

function renderHeading(level: number, key: string, content: ReactNode): ReactNode {
  switch (level) {
    case 1:
      return <h1 key={key}>{content}</h1>;
    case 2:
      return <h2 key={key}>{content}</h2>;
    case 3:
      return <h3 key={key}>{content}</h3>;
    case 4:
      return <h4 key={key}>{content}</h4>;
    case 5:
      return <h5 key={key}>{content}</h5>;
    default:
      return <h6 key={key}>{content}</h6>;
  }
}

function renderTextBlock(
  block: string,
  blockKey: string,
  identities: readonly Identity[],
  hasStudio: boolean,
  onOpenFile?: (path: string) => void,
  onJumpSeq?: (seq: number) => void,
  allowedBlobShas?: ReadonlySet<string>,
  onOpenChain?: (seq: number) => void,
  openChainLabel?: string,
): ReactNode[] {
  const lines = block.split('\n');
  const elements: ReactNode[] = [];
  let i = 0;
  let subIdx = 0;

  while (i < lines.length) {
    const line = lines[i] ?? '';
    const headingMatch = HEADING_RE.exec(line.trim());

    if (headingMatch && headingMatch[1] && headingMatch[2]) {
      const hKey = `${blockKey}-h-${subIdx++}`;
      elements.push(
        renderHeading(
          headingMatch[1].length,
          hKey,
          renderInline(
            headingMatch[2].trim(),
            hKey,
            identities,
            hasStudio,
            onOpenFile,
            onJumpSeq,
            allowedBlobShas,
          ),
        ),
      );
      i++;
    } else if (HR_RE.test(line.trim())) {
      elements.push(<hr key={`${blockKey}-hr-${subIdx++}`} />);
      i++;
    } else if (isTableStart(lines, i)) {
      const headers = splitTableCells(lines[i] ?? '');
      i += 2; // Skip header and separator lines
      const rows: string[][] = [];
      while (i < lines.length) {
        const cur = lines[i];
        if (!cur || !cur.includes('|')) break;
        rows.push(splitTableCells(cur));
        i++;
      }
      const tblKey = `${blockKey}-tbl-${subIdx++}`;
      elements.push(
        <table key={tblKey}>
          <thead>
            <tr>
              {headers.map((cell, cIdx) => (
                <th key={`${tblKey}-th-${cIdx}`}>
                  {renderInline(
                    cell,
                    `${tblKey}-th-${cIdx}`,
                    identities,
                    hasStudio,
                    onOpenFile,
                    onJumpSeq,
                    allowedBlobShas,
                  )}
                </th>
              ))}
            </tr>
          </thead>
          {rows.length > 0 && (
            <tbody>
              {rows.map((cells, rIdx) => (
                <tr key={`${tblKey}-tr-${rIdx}`}>
                  {headers.map((_, cIdx) => (
                    <td key={`${tblKey}-td-${rIdx}-${cIdx}`}>
                      {renderInline(
                        cells[cIdx] ?? '',
                        `${tblKey}-td-${rIdx}-${cIdx}`,
                        identities,
                        hasStudio,
                        onOpenFile,
                        onJumpSeq,
                        allowedBlobShas,
                      )}
                    </td>
                  ))}
                </tr>
              ))}
            </tbody>
          )}
        </table>,
      );
    } else if (UL_RE.test(line)) {
      const listItems: string[] = [];
      while (i < lines.length) {
        const cur = lines[i];
        if (cur === undefined || !UL_RE.test(cur)) break;
        listItems.push(cur.trim().replace(/^[-*]\s+/, ''));
        i++;
      }
      const ulKey = `${blockKey}-ul-${subIdx++}`;
      elements.push(
        <ul key={ulKey}>
          {listItems.map((itemText, liIdx) => {
            const taskMatch = /^\[([ xX])\]\s+(.*)$/.exec(itemText);
            if (taskMatch) {
              const checked = taskMatch[1]?.toLowerCase() === 'x';
              const body = taskMatch[2] ?? '';
              return (
                <li key={`${ulKey}-${liIdx}`} className="md-task-item">
                  <input type="checkbox" checked={checked} readOnly />
                  <span>
                    {renderInline(
                      body,
                      `${ulKey}-${liIdx}`,
                      identities,
                      hasStudio,
                      onOpenFile,
                      onJumpSeq,
                      allowedBlobShas,
                    )}
                  </span>
                </li>
              );
            }
            return (
              <li key={`${ulKey}-${liIdx}`}>
                {renderInline(
                  itemText,
                  `${ulKey}-${liIdx}`,
                  identities,
                  hasStudio,
                  onOpenFile,
                  onJumpSeq,
                  allowedBlobShas,
                )}
              </li>
            );
          })}
        </ul>,
      );
    } else if (OL_RE.test(line)) {
      const listItems: string[] = [];
      while (i < lines.length) {
        const cur = lines[i];
        if (cur === undefined || !OL_RE.test(cur)) break;
        listItems.push(cur.trim().replace(/^\d+\.\s+/, ''));
        i++;
      }
      const olKey = `${blockKey}-ol-${subIdx++}`;
      elements.push(
        <ol key={olKey}>
          {listItems.map((itemText, liIdx) => (
            <li key={`${olKey}-${liIdx}`}>
              {renderInline(
                itemText,
                `${olKey}-${liIdx}`,
                identities,
                hasStudio,
                onOpenFile,
                onJumpSeq,
                allowedBlobShas,
              )}
            </li>
          ))}
        </ol>,
      );
    } else if (BQ_RE.test(line)) {
      const qLines: string[] = [];
      while (i < lines.length) {
        const cur = lines[i];
        if (cur === undefined || !BQ_RE.test(cur)) break;
        qLines.push(cur.replace(/^>\s?/, ''));
        i++;
      }
      const bqKey = `${blockKey}-bq-${subIdx++}`;
      const quoteHdr = qLines[0] !== undefined ? parseStructuredQuoteHeader(qLines[0]) : null;
      if (quoteHdr) {
        const bodyLines = [
          ...(quoteHdr.inlineRemainder ? [quoteHdr.inlineRemainder] : []),
          ...qLines.slice(1),
        ];
        elements.push(
          <div key={bqKey} className="dl-inline-quote" data-quoted-seq={quoteHdr.seq}>
            <div className="dl-inline-quote-head">
              <span className="dl-inline-quote-meta">
                {hasStudio && <Avatar address={quoteHdr.author} size="xs" disablePopover />}
                {renderMentionNode(quoteHdr.author, `${bqKey}-author`, hasStudio)}
                <a
                  href={`#post-${quoteHdr.seq}`}
                  className="gl-reply-pill mono"
                  onClick={(e) => {
                    if (onOpenChain) {
                      e.preventDefault();
                      onOpenChain(quoteHdr.seq);
                    } else if (onJumpSeq) {
                      e.preventDefault();
                      onJumpSeq(quoteHdr.seq);
                    }
                  }}
                >
                  #{quoteHdr.seq}
                </a>
              </span>
              {onOpenChain && (
                <button
                  type="button"
                  className="dl-chain-pill is-visible"
                  onClick={() => onOpenChain(quoteHdr.seq)}
                >
                  {openChainLabel ?? 'View chain'}
                </button>
              )}
            </div>
            {bodyLines.length > 0 && (
              <div className="dl-inline-quote-text">
                {bodyLines.map((qLine, qIdx) => (
                  <Fragment key={`${bqKey}-ql-${qIdx}`}>
                    {qIdx > 0 && <br />}
                    {renderInline(
                      qLine,
                      `${bqKey}-ql-${qIdx}`,
                      identities,
                      hasStudio,
                      onOpenFile,
                      onJumpSeq,
                      allowedBlobShas,
                    )}
                  </Fragment>
                ))}
              </div>
            )}
          </div>,
        );
      } else {
        elements.push(
          <blockquote key={bqKey}>
            {qLines.map((qLine, qIdx) => (
              <Fragment key={`${bqKey}-${qIdx}`}>
                {qIdx > 0 && <br />}
                {renderInline(
                  qLine,
                  `${bqKey}-${qIdx}`,
                  identities,
                  hasStudio,
                  onOpenFile,
                  onJumpSeq,
                  allowedBlobShas,
                )}
              </Fragment>
            ))}
          </blockquote>,
        );
      }
    } else {
      const pLines: string[] = [];
      while (i < lines.length) {
        const cur = lines[i];
        if (
          cur === undefined ||
          HEADING_RE.test(cur.trim()) ||
          HR_RE.test(cur.trim()) ||
          UL_RE.test(cur) ||
          OL_RE.test(cur) ||
          BQ_RE.test(cur) ||
          isTableStart(lines, i)
        ) {
          break;
        }
        pLines.push(cur);
        i++;
      }
      if (pLines.length === 0) {
        i++;
        continue;
      }
      const pKey = `${blockKey}-p-${subIdx++}`;
      elements.push(
        <p key={pKey}>
          {pLines.map((pLine, pIdx) => (
            <Fragment key={`${pKey}-${pIdx}`}>
              {pIdx > 0 && <br />}
              {renderInline(
                pLine,
                `${pKey}-${pIdx}`,
                identities,
                hasStudio,
                onOpenFile,
                onJumpSeq,
                allowedBlobShas,
              )}
            </Fragment>
          ))}
        </p>,
      );
    }
  }

  return elements;
}

/**
 * Renders inline `@identity` mentions and strips `~<uuid>` tokens inside single-line prose
 * (such as timeline system events or sidebar project descriptions).
 */
export function InlineMentionText({ text }: { text: string }) {
  const studioCtx = useContext(StudioContext);
  const identities = studioCtx?.identities ?? [];
  const hasStudio = Boolean(studioCtx);
  const pattern = new RegExp(
    [
      '`(?<inlineCode>[^`]+)`',
      `(?<![A-Za-z0-9._~@-])@(?<mention>${MENTION_LOCAL_PART}(?:~[A-Za-z0-9._-]+)?@${MENTION_SITE_PART}(?:~[A-Za-z0-9._-]+)?)`,
      `(?<![A-Za-z0-9._~@-])@(?<uuidMention>${MENTION_LOCAL_PART}~${HEX_UUID_PART})(?![A-Za-z0-9_~@-])`,
      `(?<![A-Za-z0-9._~@-])@(?<bareMention>${MENTION_LOCAL_PART})(?![A-Za-z0-9_~@-])`,
    ].join('|'),
    'g',
  );
  const nodes: ReactNode[] = [];
  let lastIndex = 0;
  let tokenIdx = 0;
  let match: RegExpExecArray | null;
  while ((match = pattern.exec(text)) !== null) {
    if (match.index > lastIndex) {
      nodes.push(stripAddressUuids(text.slice(lastIndex, match.index)));
    }
    const tokenKey = `inline-m-${tokenIdx++}`;
    const groups = match.groups ?? {};
    if (groups.inlineCode !== undefined) {
      nodes.push(
        <code key={tokenKey} className="md-inline-code">
          {stripAddressUuids(groups.inlineCode)}
        </code>,
      );
    } else if (groups.mention !== undefined) {
      nodes.push(renderMentionNode(groups.mention, tokenKey, hasStudio));
    } else if (groups.uuidMention !== undefined) {
      nodes.push(renderMentionNode(groups.uuidMention, tokenKey, hasStudio));
    } else if (groups.bareMention !== undefined) {
      const resolved = resolveUniqueBareMention(groups.bareMention, identities);
      if (resolved) {
        nodes.push(renderMentionNode(resolved.address, tokenKey, hasStudio));
      } else {
        nodes.push(`@${groups.bareMention}`);
      }
    }
    lastIndex = pattern.lastIndex;
  }
  if (lastIndex < text.length) {
    nodes.push(stripAddressUuids(text.slice(lastIndex)));
  }
  return <>{nodes}</>;
}

/**
 * Interactive GFM Markdown renderer for thread notes, summaries, and Composer preview,
 * preserving Chobits `@identity`, `chobits-file://`, and `#seq` links plus Shiki code blocks.
 */
export function MarkdownBody({
  text,
  attachments,
  onOpenFile,
  onJumpSeq,
  onOpenChain,
  openChainLabel,
}: MarkdownBodyProps) {
  const studioCtx = useContext(StudioContext);
  const identities = studioCtx?.identities ?? [];
  const hasStudio = Boolean(studioCtx);
  const allowedBlobShas =
    attachments !== undefined
      ? new Set(
          attachments
            .map((att) => parseChobitsBlobUri(att.uri)?.sha256)
            .filter((sha): sha is string => Boolean(sha)),
        )
      : undefined;

  const normalized = (text || '').replace(/\r\n/g, '\n');
  if (!normalized.trim()) {
    return null;
  }

  const parts: ReactNode[] = [];
  const codeBlockRegex = /```([a-zA-Z0-9_+-]*)[ \t]*\n([\s\S]*?)```/g;
  let lastIndex = 0;
  let segIdx = 0;

  let match: RegExpExecArray | null;
  while ((match = codeBlockRegex.exec(normalized)) !== null) {
    if (match.index > lastIndex) {
      const textChunk = normalized.slice(lastIndex, match.index);
      const blocks = textChunk.split(/\n{2,}/).filter((b) => b.trim().length > 0);
      for (const block of blocks) {
        parts.push(
          ...renderTextBlock(
            block,
            `seg-${segIdx++}`,
            identities,
            hasStudio,
            onOpenFile,
            onJumpSeq,
            allowedBlobShas,
            onOpenChain,
            openChainLabel,
          ),
        );
      }
    }

    const lang = match[1] ?? '';
    const code = stripAddressUuids((match[2] ?? '').replace(/\n$/, ''));
    parts.push(<ShikiCodeBlock key={`code-${segIdx++}`} code={code} language={lang || undefined} />);

    lastIndex = codeBlockRegex.lastIndex;
  }

  if (lastIndex < normalized.length) {
    const tail = normalized.slice(lastIndex);
    const blocks = tail.split(/\n{2,}/).filter((b) => b.trim().length > 0);
    for (const block of blocks) {
      parts.push(
        ...renderTextBlock(
          block,
          `seg-${segIdx++}`,
          identities,
          hasStudio,
          onOpenFile,
          onJumpSeq,
          allowedBlobShas,
          onOpenChain,
          openChainLabel,
        ),
      );
    }
  }

  return <>{parts}</>;
}
