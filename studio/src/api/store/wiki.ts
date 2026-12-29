import { prettifyComposerText } from '../../lib/identityPrettifier';
import { tStore } from '../../i18n/storeMessages';
import { canTalkInProjectHelper } from '../studioPermissions';
import { nowTime, shortHex } from '../studioHelpers';
import * as api from '../httpClient';
import type { StudioApi } from '../studioContext';
import type { ReadState, ActionServices } from './services';

type Dependencies = Pick<ActionServices,
  | 'connected' | 'loc' | 'formatActionError' | 'withCanManageProject' | 'setWikiByProject'
  | 'setActiveWikiSlugByProject' | 'setWikiDraftMode' | 'setWikiDraftGroup' | 'setWikiDraftTitle'
  | 'setWikiDraftBody'
> & ReadState<
  | 'activeWikiSlugByProject' | 'isSiteAdmin' | 'projectsById' | 'viewer' | 'wikiByProject'
>;

export function createWikiActions({
  read, connected, loc, formatActionError, withCanManageProject, setWikiByProject,
  setActiveWikiSlugByProject, setWikiDraftMode, setWikiDraftGroup, setWikiDraftTitle, setWikiDraftBody,
}: Dependencies) {
  return {
    selectProjectWikiPage(projectId, slug) { setActiveWikiSlugByProject((prev) => ({ ...prev, [projectId]: slug })); setWikiDraftMode('view'); },
    startNewWikiPage(projectId, defaultGroup) {
      const cur = read();
      const proj = cur.projectsById.get(projectId);
      if (!proj || !canTalkInProjectHelper(proj, cur.viewer, cur.isSiteAdmin)) return;
      setWikiDraftGroup(defaultGroup?.trim() || cur.wikiByProject[projectId]?.[0]?.group || tStore(loc(), 'defaultWikiPageGroup'));
      setWikiDraftTitle(''); setWikiDraftBody('# '); setWikiDraftMode('new');
    },
    startEditWikiPage(projectId, slug) {
      const cur = read();
      const proj = cur.projectsById.get(projectId);
      if (!proj || !canTalkInProjectHelper(proj, cur.viewer, cur.isSiteAdmin)) return;
      const pages = cur.wikiByProject[projectId] ?? [];
      const tp = pages.find((p) => p.slug === (slug ?? cur.activeWikiSlugByProject[projectId] ?? pages[0]?.slug)) ?? pages[0];
      if (!tp) return;
      setActiveWikiSlugByProject((p) => ({ ...p, [projectId]: tp.slug }));
      setWikiDraftGroup(tp.group || tStore(loc(), 'defaultWikiPageGroup')); setWikiDraftTitle(tp.title); setWikiDraftBody(prettifyComposerText(tp.body)); setWikiDraftMode('edit');
    },
    updateWikiDraft(patch) {
      if (patch.group !== undefined) setWikiDraftGroup(patch.group);
      if (patch.title !== undefined) setWikiDraftTitle(patch.title);
      if (patch.body !== undefined) setWikiDraftBody(prettifyComposerText(patch.body));
    },
    cancelWikiPageEdit() { setWikiDraftMode('view'); },
    async saveProjectWikiPage(projectId, input) {
      const cur = read();
      const proj = cur.projectsById.get(projectId);
      if (!proj || !canTalkInProjectHelper(proj, cur.viewer, cur.isSiteAdmin)) return {};
      const currentLoc = loc();
      const group = input.group?.trim() || tStore(currentLoc, 'defaultWikiPageGroup');
      const title = input.title.trim() || tStore(currentLoc, 'defaultWikiPageTitle');
      const { body } = input;
      const updatedAt = nowTime();
      const existing = cur.wikiByProject[projectId] ?? [];
      let slugVal = input.originalSlug;
      if (!slugVal) {
        const base = title.toLowerCase().replace(/[^a-z0-9]+/g, '-').replace(/^-+|-+$/g, '') || `page-${shortHex(4)}`;
        slugVal = existing.some((p) => p.slug === base) ? `${base}-${shortHex(3)}` : base;
      }
      const s = slugVal;
      if (!connected) {
        const localPage = { slug: s, group, title, body, updatedAt, updatedBy: cur.viewer };
        setWikiByProject((p) => {
          const list = p[projectId] ?? [];
          return { ...p, [projectId]: list.some((x) => x.slug === s) ? list.map((x) => (x.slug === s ? { ...x, group, title, body, updatedAt, updatedBy: cur.viewer } : x)) : [...list, localPage] };
        });
        setActiveWikiSlugByProject((p) => ({ ...p, [projectId]: s }));
        setWikiDraftMode('view');
        return { slug: s };
      }
      try {
        const srv = await (input.originalSlug
          ? api.apiUpsertWikiPage(projectId, s, { group, title, body })
          : api.apiCreateWikiPage(projectId, { slug: s, group, title, body }));
        const nextSlug = srv?.slug ?? s;
        const page = srv?.slug ? srv : { slug: s, group, title, body, updatedAt, updatedBy: cur.viewer };
        setWikiByProject((p) => {
          const list = p[projectId] ?? [];
          return {
            ...p,
            [projectId]: list.some((x) => x.slug === s || x.slug === nextSlug)
              ? list.map((x) => (x.slug === s || x.slug === nextSlug ? page : x))
              : [...list, page],
          };
        });
        setActiveWikiSlugByProject((p) => ({ ...p, [projectId]: nextSlug }));
        setWikiDraftMode('view');
        return { slug: nextSlug };
      } catch (err) {
        return { error: formatActionError(err) };
      }
    },
    async deleteProjectWikiPage(projectId, slug) {
      const cur = read();
      const list = cur.wikiByProject[projectId] ?? [];
      if (!withCanManageProject(projectId) || list.length <= 1) return {};
      if (connected) {
        try {
          await api.apiDeleteWikiPage(projectId, slug);
        } catch (err) {
          return { error: formatActionError(err) };
        }
      }
      const latestList = read().wikiByProject[projectId] ?? list;
      const nextList = latestList.filter((p) => p.slug !== slug);
      setWikiByProject((prev) => ({ ...prev, [projectId]: nextList }));
      setActiveWikiSlugByProject((prev) => ({ ...prev, [projectId]: nextList[0]?.slug ?? 'home' }));
      return {};
    },
  } satisfies Partial<StudioApi>;
}
