import { describe, expect, it } from 'vitest';
import { INITIAL_THREADS } from '../__tests__/fixtures';
import {
  buildStudioUrl,
  parseStudioLocation,
  resolveThreadFromRef,
} from './studioRouter';

describe('studioRouter URL parsing & building', () => {
  it('parses root dashboard, wiki, settings, project, and project-wiki routes', () => {
    expect(parseStudioLocation(null).centerView).toBe('dashboard');
    expect(parseStudioLocation({ pathname: '/', search: '', hash: '' }).centerView).toBe('dashboard');
    expect(parseStudioLocation({ pathname: '/wiki', search: '', hash: '' }).centerView).toBe('wiki');
    expect(parseStudioLocation({ pathname: '/cronjobs', search: '', hash: '' }).centerView).toBe(
      'cronjobs',
    );
    expect(parseStudioLocation({ pathname: '/automations', search: '', hash: '' }).centerView).toBe(
      'cronjobs',
    );
    expect(
      buildStudioUrl({
        centerView: 'cronjobs',
        threadId: null,
        projectId: null,
        wikiSlug: null,
        rightPanelOpen: false,
        rightPanelMode: 'info',
        fileBrowserOpen: false,
      }),
    ).toBe('/cronjobs');
    expect(parseStudioLocation({ pathname: '/settings', search: '', hash: '' })).toMatchObject({
      centerView: 'settings',
      settingsSection: 'general',
    });
    expect(
      parseStudioLocation({ pathname: '/settings/resources', search: '', hash: '' }),
    ).toMatchObject({
      centerView: 'settings',
      settingsSection: 'resources',
    });
    expect(
      parseStudioLocation({ pathname: '/settings/resources/history', search: '', hash: '' }),
    ).toMatchObject({
      centerView: 'settings',
      settingsSection: 'resources-history',
    });
    expect(
      parseStudioLocation({ pathname: '/settings/approvals', search: '', hash: '' }),
    ).toMatchObject({
      centerView: 'settings',
      settingsSection: 'resources-history',
    });
    expect(
      buildStudioUrl({
        centerView: 'settings',
        threadId: null,
        projectId: null,
        wikiSlug: null,
        settingsSection: 'resources',
        rightPanelOpen: false,
        rightPanelMode: 'info',
        fileBrowserOpen: false,
      }),
    ).toBe('/settings/resources');
    expect(
      buildStudioUrl({
        centerView: 'settings',
        threadId: null,
        projectId: null,
        wikiSlug: null,
        settingsSection: 'resources-history',
        rightPanelOpen: false,
        rightPanelMode: 'info',
        fileBrowserOpen: false,
      }),
    ).toBe('/settings/resources/history');

    const proj = parseStudioLocation({ pathname: '/projects/proj-alpha', search: '', hash: '' });
    expect(proj.centerView).toBe('project');
    expect(proj.projectId).toBe('proj-alpha');

    const wikiRoot = parseStudioLocation({
      pathname: '/projects/proj-alpha/wiki',
      search: '',
      hash: '',
    });
    expect(wikiRoot.centerView).toBe('project-wiki');
    expect(wikiRoot.projectId).toBe('proj-alpha');
    expect(wikiRoot.wikiSlug).toBeNull();

    const wikiPage = parseStudioLocation({
      pathname: '/projects/proj%201/wiki/getting-started',
      search: '',
      hash: '',
    });
    expect(wikiPage.centerView).toBe('project-wiki');
    expect(wikiPage.projectId).toBe('proj 1');
    expect(wikiPage.wikiSlug).toBe('getting-started');
  });

  it('parses thread routes, right panel queries, editor file params, and post anchors', () => {
    const basic = parseStudioLocation({ pathname: '/threads/th-42', search: '', hash: '' });
    expect(basic.centerView).toBe('thread');
    expect(basic.threadRef).toBe('th-42');
    expect(basic.rightPanelOpen).toBeUndefined();

    const devtools = parseStudioLocation({
      pathname: '/threads/th-42',
      search: '?panel=devtools',
      hash: '#post-6',
    });
    expect(devtools.rightPanelOpen).toBe(true);
    expect(devtools.rightPanelMode).toBe('devtools');
    expect(devtools.postSeq).toBe(6);

    const secretsPanel = parseStudioLocation({
      pathname: '/threads/th-42',
      search: '?panel=secrets',
      hash: '',
    });
    expect(secretsPanel.rightPanelOpen).toBe(true);
    expect(secretsPanel.rightPanelMode).toBe('secrets');

    const editor = parseStudioLocation({
      pathname: '/t/42',
      search: '?panel=editor&file=rtl%2Fcache_ctrl.sv&tree=1',
      hash: '',
    });
    expect(editor.centerView).toBe('thread');
    expect(editor.threadRef).toBe('42');
    expect(editor.rightPanelOpen).toBe(true);
    expect(editor.rightPanelMode).toBe('editor');
    expect(editor.editorFile).toBe('rtl/cache_ctrl.sv');
    expect(editor.fileBrowserOpen).toBe(true);

    const hiddenPanel = parseStudioLocation({
      pathname: '/threads/th-42',
      search: '?panel=none',
      hash: '',
    });
    expect(hiddenPanel.rightPanelOpen).toBe(false);

    const focused = parseStudioLocation({
      pathname: '/threads/th-8',
      search: '?focus=4',
      hash: '',
    });
    expect(focused.centerView).toBe('thread');
    expect(focused.threadRef).toBe('th-8');
    expect(focused.focusSeq).toBe(4);

    expect(
      parseStudioLocation({ pathname: '/threads/th-8', search: '?focus=0', hash: '' }).focusSeq,
    ).toBeUndefined();
    expect(
      parseStudioLocation({ pathname: '/threads/th-8', search: '?focus=-1', hash: '' }).focusSeq,
    ).toBeUndefined();
    expect(
      parseStudioLocation({ pathname: '/threads/th-8', search: '?focus=abc', hash: '' }).focusSeq,
    ).toBeUndefined();

    const legacyHash = parseStudioLocation({
      pathname: '/',
      search: '',
      hash: '#thread-42-post-6',
    });
    expect(legacyHash.centerView).toBe('thread');
    expect(legacyHash.threadRef).toBe('42');
    expect(legacyHash.postSeq).toBe(6);
  });

  it('falls back to dashboard for unknown paths and builds canonical URLs cleanly', () => {
    expect(
      parseStudioLocation({ pathname: '/nonexistent/deep/path', search: '', hash: '' }).centerView,
    ).toBe('dashboard');

    expect(
      buildStudioUrl({
        centerView: 'thread',
        threadId: 'th-42',
        projectId: null,
        wikiSlug: null,
        rightPanelOpen: true,
        rightPanelMode: 'info',
        fileBrowserOpen: false,
      }),
    ).toBe('/threads/th-42');

    expect(
      buildStudioUrl({
        centerView: 'thread',
        threadId: 'th-42',
        projectId: null,
        wikiSlug: null,
        rightPanelOpen: true,
        rightPanelMode: 'secrets',
        fileBrowserOpen: false,
      }),
    ).toBe('/threads/th-42?panel=secrets');

    expect(
      buildStudioUrl({
        centerView: 'thread',
        threadId: 'th-42',
        projectId: null,
        wikiSlug: null,
        rightPanelOpen: true,
        rightPanelMode: 'editor',
        fileBrowserOpen: true,
        activeEditorFile: 'rtl/cache_ctrl.sv',
        scrollPostSeq: 6,
      }),
    ).toBe('/threads/th-42?panel=editor&file=rtl%2Fcache_ctrl.sv&tree=1#post-6');

    expect(
      buildStudioUrl({
        centerView: 'thread',
        threadId: 'th-8',
        projectId: null,
        wikiSlug: null,
        rightPanelOpen: false,
        rightPanelMode: 'info',
        fileBrowserOpen: false,
        focusPostSeq: 4,
        scrollPostSeq: 5,
      }),
    ).toBe('/threads/th-8?panel=none&focus=4#post-5');

    expect(
      buildStudioUrl({
        centerView: 'project-wiki',
        threadId: 'th-42',
        projectId: 'proj-alpha',
        wikiSlug: 'overview',
        rightPanelOpen: true,
        rightPanelMode: 'info',
        fileBrowserOpen: false,
      }),
    ).toBe('/projects/proj-alpha/wiki/overview');
  });

  it('resolves threads by either canonical id or numeric iid', () => {
    const first = INITIAL_THREADS[0]!;
    expect(resolveThreadFromRef(INITIAL_THREADS, first.id)?.id).toBe(first.id);
    expect(resolveThreadFromRef(INITIAL_THREADS, String(first.iid))?.id).toBe(first.id);
    expect(resolveThreadFromRef(INITIAL_THREADS, 'missing-thread')).toBeUndefined();
  });

  it('supports subpath deployments via basePath option (e.g. static demo hosting)', () => {
    const parsedRoot = parseStudioLocation(
      { pathname: '/studio-demo/', search: '', hash: '' },
      { basePath: '/studio-demo/' },
    );
    expect(parsedRoot.centerView).toBe('dashboard');

    const parsedThread = parseStudioLocation(
      { pathname: '/studio-demo/threads/th-58', search: '?panel=runs', hash: '#post-2' },
      { basePath: '/studio-demo/' },
    );
    expect(parsedThread.centerView).toBe('thread');
    expect(parsedThread.threadRef).toBe('th-58');
    expect(parsedThread.rightPanelMode).toBe('runs');
    expect(parsedThread.postSeq).toBe(2);

    expect(
      buildStudioUrl(
        {
          centerView: 'dashboard',
          threadId: null,
          projectId: null,
          wikiSlug: null,
          rightPanelOpen: false,
          rightPanelMode: 'info',
          fileBrowserOpen: false,
        },
        { basePath: '/studio-demo/' },
      ),
    ).toBe('/studio-demo/');

    expect(
      buildStudioUrl(
        {
          centerView: 'thread',
          threadId: 'th-58',
          projectId: null,
          wikiSlug: null,
          rightPanelOpen: true,
          rightPanelMode: 'runs',
          fileBrowserOpen: false,
          scrollPostSeq: 2,
        },
        { basePath: '/studio-demo/' },
      ),
    ).toBe('/studio-demo/threads/th-58?panel=runs#post-2');
  });
});

it('round trips project sections under the Studio base path', () => {
  for (const projectSection of ['threads', 'board', 'settings'] as const) {
    const pathname = buildStudioUrl({
      centerView: 'project', projectId: 'chip core', projectSection, threadId: null, wikiSlug: null,
      rightPanelOpen: false, rightPanelMode: 'info', fileBrowserOpen: false,
    }, { basePath: '/app/' });
    expect(pathname).toBe('/app/projects/chip%20core/' + projectSection);
    expect(parseStudioLocation({ pathname, search: '', hash: '' }, { basePath: '/app/' }))
      .toMatchObject({ centerView: 'project', projectId: 'chip core', projectSection });
  }
});
