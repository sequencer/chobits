import { Fragment, type ReactNode } from 'react';
import { IdentityBadge } from '../components/IdentityBadge';
import { ShikiCodeBlock } from '../components/ShikiCodeBlock';

export interface MarkdownBodyProps {
  text: string;
  onOpenFile?: (path: string) => void;
  onJumpSeq?: (seq: number) => void;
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

function buildInlinePattern(flags: InlineFlags): RegExp {
  const parts: string[] = ['`(?<inlineCode>[^`]+)`'];
  if (flags.bold) {
    parts.push('\\*\\*(?<bold>[^*]+)\\*\\*');
  }
  if (flags.strike) {
    parts.push('~~(?<strike>[^~]+)~~');
  }
  if (flags.italic) {
    parts.push('\\*(?<italic>[^\\s*](?:[^*]*?[^\\s*])?)\\*');
  }
  parts.push(
    '\\[(?<linkText>[^\\]]+)\\]\\((?<linkUrl>(?:https?:\\/\\/|mailto:)[^\\s)]+)\\)',
    'misaka-file:\\/\\/(?<fileRaw>[A-Za-z0-9._/\\-]+)',
    '@(?<mention>[A-Za-z0-9._-]+@[A-Za-z0-9._-]+)',
    '(?<seqPrefix>^|[\\s(])#(?<seqNum>\\d+)\\b',
  );
  return new RegExp(parts.join('|'), 'g');
}

function renderInline(
  text: string,
  keyPrefix: string,
  onOpenFile?: (path: string) => void,
  onJumpSeq?: (seq: number) => void,
  flags: InlineFlags = { bold: true, italic: true, strike: true },
): ReactNode[] {
  const pattern = buildInlinePattern(flags);
  const nodes: ReactNode[] = [];
  let lastIndex = 0;
  let tokenIdx = 0;

  let match: RegExpExecArray | null;
  while ((match = pattern.exec(text)) !== null) {
    if (match.index > lastIndex) {
      nodes.push(text.slice(lastIndex, match.index));
    }

    const tokenKey = `${keyPrefix}-t-${tokenIdx++}`;
    const groups = match.groups ?? {};

    if (groups.inlineCode !== undefined) {
      nodes.push(
        <code key={tokenKey} className="md-inline-code">
          {groups.inlineCode}
        </code>,
      );
    } else if (groups.bold !== undefined) {
      nodes.push(
        <strong key={tokenKey}>
          {renderInline(groups.bold, tokenKey, onOpenFile, onJumpSeq, {
            ...flags,
            bold: false,
          })}
        </strong>,
      );
    } else if (groups.strike !== undefined) {
      nodes.push(
        <del key={tokenKey}>
          {renderInline(groups.strike, tokenKey, onOpenFile, onJumpSeq, {
            ...flags,
            strike: false,
          })}
        </del>,
      );
    } else if (groups.italic !== undefined) {
      nodes.push(
        <em key={tokenKey}>
          {renderInline(groups.italic, tokenKey, onOpenFile, onJumpSeq, {
            ...flags,
            italic: false,
          })}
        </em>,
      );
    } else if (groups.linkText !== undefined && groups.linkUrl !== undefined) {
      nodes.push(
        <a key={tokenKey} href={groups.linkUrl} target="_blank" rel="noreferrer">
          {groups.linkText}
        </a>,
      );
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
            <code className="mono">misaka-file://{filePath}</code>
          </button>,
        );
      } else {
        nodes.push(`misaka-file://${groups.fileRaw}`);
      }
      if (trailing) {
        nodes.push(trailing);
      }
    } else if (groups.mention !== undefined) {
      nodes.push(<IdentityBadge key={tokenKey} asMentionChip address={groups.mention} />);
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
    nodes.push(text.slice(lastIndex));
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
  onOpenFile?: (path: string) => void,
  onJumpSeq?: (seq: number) => void,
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
          renderInline(headingMatch[2].trim(), hKey, onOpenFile, onJumpSeq),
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
                  {renderInline(cell, `${tblKey}-th-${cIdx}`, onOpenFile, onJumpSeq)}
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
                        onOpenFile,
                        onJumpSeq,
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
                  <span>{renderInline(body, `${ulKey}-${liIdx}`, onOpenFile, onJumpSeq)}</span>
                </li>
              );
            }
            return (
              <li key={`${ulKey}-${liIdx}`}>
                {renderInline(itemText, `${ulKey}-${liIdx}`, onOpenFile, onJumpSeq)}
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
              {renderInline(itemText, `${olKey}-${liIdx}`, onOpenFile, onJumpSeq)}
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
      elements.push(
        <blockquote key={bqKey}>
          {qLines.map((qLine, qIdx) => (
            <Fragment key={`${bqKey}-${qIdx}`}>
              {qIdx > 0 && <br />}
              {renderInline(qLine, `${bqKey}-${qIdx}`, onOpenFile, onJumpSeq)}
            </Fragment>
          ))}
        </blockquote>,
      );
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
              {renderInline(pLine, `${pKey}-${pIdx}`, onOpenFile, onJumpSeq)}
            </Fragment>
          ))}
        </p>,
      );
    }
  }

  return elements;
}

/**
 * Interactive GFM Markdown renderer for thread notes, summaries, and Composer preview,
 * preserving Misakas `@identity`, `misaka-file://`, and `#seq` links plus Shiki code blocks.
 */
export function MarkdownBody({ text, onOpenFile, onJumpSeq }: MarkdownBodyProps) {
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
        parts.push(...renderTextBlock(block, `seg-${segIdx++}`, onOpenFile, onJumpSeq));
      }
    }

    const lang = match[1] ?? '';
    const code = (match[2] ?? '').replace(/\n$/, '');
    parts.push(<ShikiCodeBlock key={`code-${segIdx++}`} code={code} language={lang || undefined} />);

    lastIndex = codeBlockRegex.lastIndex;
  }

  if (lastIndex < normalized.length) {
    const tail = normalized.slice(lastIndex);
    const blocks = tail.split(/\n{2,}/).filter((b) => b.trim().length > 0);
    for (const block of blocks) {
      parts.push(...renderTextBlock(block, `seg-${segIdx++}`, onOpenFile, onJumpSeq));
    }
  }

  return <>{parts}</>;
}
