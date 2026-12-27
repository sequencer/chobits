import { describe, expect, it } from 'vitest';
import type { Identity, Thread } from '../../types/models';
import {
  bestFuzzyScore,
  buildOrderedMentionKeys,
  buildRootMentionGroups,
  computeAutoGrowHeight,
  computeCenteredIslandRect,
  computeInlineDialogSize,
  computeMentionPlacement,
  computeSymmetricResize,
  findMentionToken,
  fuzzyMatchScore,
  getSupportedModelsForHarness,
  getThinkingEffortsForModel,
  prepareThreadAgent, selectedThreadAgent, threadAgentDraftAddress,
  NT_AUTO_GROW_LINES,
  NT_DEFAULT_HEIGHT,
  NT_DEFAULT_WIDTH,
  NT_LINE_HEIGHT,
  NT_MIN_HEIGHT,
  NT_MIN_WIDTH,
  NT_VIEWPORT_MARGIN,
} from './newThreadIsland';

describe('newThreadIsland helpers', () => {
  it('prepares a named new-thread agent without creating an account until the opening post is submitted', () => {
    const pending = prepareThreadAgent({ workerAddress: 'codex@laptop', model: 'reviewer-v1', reasoningEffort: 'medium' }, []);
    expect(pending.name).toMatch(/^codex-[a-f0-9]{10}$/);
    expect(pending.originThreadId).toBeUndefined();
    const address = threadAgentDraftAddress(pending);
    expect(address).toBe(`${pending.name}@laptop`);
    expect(selectedThreadAgent(`@${address} Review this patch.`, pending)).toEqual(pending);
    expect(selectedThreadAgent(`@${pending.name} Review this patch.`, pending)).toEqual(pending);
    expect(selectedThreadAgent('Review this patch without an agent.', pending)).toBeUndefined();
    expect(selectedThreadAgent(`\`@${address}\` is just an example.`, pending)).toBeUndefined();
    expect(selectedThreadAgent(`@${address}-other Review this patch.`, pending)).toBeUndefined();
  });

  it('centers and clamps island geometry across normal and small viewports', () => {
    const normal = computeCenteredIslandRect(NT_DEFAULT_WIDTH, NT_DEFAULT_HEIGHT, 1280, 800);
    expect(normal).toEqual({
      left: 300,
      top: 230,
      width: 680,
      height: 340,
    });

    const tiny = computeCenteredIslandRect(NT_DEFAULT_WIDTH, NT_DEFAULT_HEIGHT, 320, 240);
    expect(tiny.width).toBe(320 - NT_VIEWPORT_MARGIN * 2);
    expect(tiny.height).toBe(240 - NT_VIEWPORT_MARGIN * 2);
    expect(tiny.left).toBe(NT_VIEWPORT_MARGIN);
    expect(tiny.top).toBe(NT_VIEWPORT_MARGIN);

    const belowMin = computeCenteredIslandRect(100, 80, 1280, 800);
    expect(belowMin.width).toBe(NT_MIN_WIDTH);
    expect(belowMin.height).toBe(NT_MIN_HEIGHT);
    expect(belowMin.left).toBe(Math.round((1280 - NT_MIN_WIDTH) / 2));
    expect(belowMin.top).toBe(Math.round((800 - NT_MIN_HEIGHT) / 2));
  });

  it('resizes symmetrically on edges and corners while staying centered', () => {
    const east = computeSymmetricResize(600, 300, 25, 0, 'e', 1200, 800);
    expect(east.width).toBe(650);
    expect(east.height).toBe(300);
    expect(east.left).toBe(Math.round((1200 - 650) / 2));

    const westShrink = computeSymmetricResize(600, 300, 30, 0, 'w', 1200, 800);
    expect(westShrink.width).toBe(540);
    expect(westShrink.left).toBe(Math.round((1200 - 540) / 2));

    const north = computeSymmetricResize(600, 300, 0, -20, 'n', 1200, 800);
    expect(north.height).toBe(340);
    expect(north.top).toBe(Math.round((800 - 340) / 2));

    const seCorner = computeSymmetricResize(600, 300, 20, 15, 'se', 1200, 800);
    expect(seCorner.width).toBe(640);
    expect(seCorner.height).toBe(330);
    expect(seCorner.left).toBe(Math.round((1200 - 640) / 2));
    expect(seCorner.top).toBe(Math.round((800 - 330) / 2));
  });

  it('grows height in 5-line increments on last line and never auto-shrinks', () => {
    const grew = computeAutoGrowHeight(340, 12, 12, 900);
    expect(grew).toBe(340 + NT_AUTO_GROW_LINES * NT_LINE_HEIGHT);

    const grewMulti = computeAutoGrowHeight(340, 18, 12, 900);
    expect(grewMulti).toBe(340 + NT_AUTO_GROW_LINES * 2 * NT_LINE_HEIGHT);

    const clamped = computeAutoGrowHeight(340, 80, 12, 500);
    expect(clamped).toBe(500 - NT_VIEWPORT_MARGIN * 2);

    const unchanged = computeAutoGrowHeight(450, 2, 17, 900);
    expect(unchanged).toBe(450);
  });

  it('keeps inline dialogs strictly smaller than the prompt input box', () => {
    const normal = computeInlineDialogSize(680, 340, 420);
    expect(normal.width).toBeLessThan(680);
    expect(normal.maxHeight).toBeLessThan(340);
    expect(normal.width).toBe(420);

    const tight = computeInlineDialogSize(300, 180, 420);
    expect(tight.width).toBeLessThan(300);
    expect(tight.maxHeight).toBeLessThan(180);

    const tiny = computeInlineDialogSize(140, 90, 420);
    expect(tiny.width).toBeLessThan(140);
    expect(tiny.maxHeight).toBeLessThan(90);
  });

  it('parses @ mention tokens cleanly and ignores mid-word @', () => {
    expect(findMentionToken('@', 1)).toEqual({ query: '', start: 0, end: 1 });
    expect(findMentionToken('hello @codex', 12)).toEqual({ query: 'codex', start: 6, end: 12 });
    expect(findMentionToken('line1\n@agy-nova@local', 21)).toEqual({
      query: 'agy-nova@local',
      start: 6,
      end: 21,
    });
    expect(findMentionToken('email foo@bar', 13)).toBeNull();
    expect(findMentionToken('hello world', 11)).toBeNull();
  });

  it('positions mention popup and keeps create item closest to cursor', () => {
    expect(computeMentionPlacement(100, 122, 800)).toBe('below');
    expect(computeMentionPlacement(680, 702, 800)).toBe('above');

    expect(buildOrderedMentionKeys('below', ['a@local', 'b@local'])).toEqual([
      'create',
      'a@local',
      'b@local',
    ]);
    expect(buildOrderedMentionKeys('above', ['a@local', 'b@local'])).toEqual([
      'a@local',
      'b@local',
      'create',
    ]);
  });

  it('scores fuzzy search queries across exact, prefix, substring, and subsequence matches', () => {
    const exact = fuzzyMatchScore('codex', 'codex')!;
    const prefix = fuzzyMatchScore('cod', 'codex-runner')!;
    const substring = fuzzyMatchScore('opus', 'claude-opus-4.5')!;
    const subseq = fuzzyMatchScore('c45', 'claude-opus-4.5')!;
    expect(exact).toBeGreaterThan(prefix);
    expect(prefix).toBeGreaterThan(substring);
    expect(substring).toBeGreaterThan(subseq);
    expect(subseq).toBeGreaterThan(0);

    expect(fuzzyMatchScore('g54', 'gpt-5.4')).not.toBeNull();
    expect(fuzzyMatchScore('xh', 'xhigh')).not.toBeNull();
    expect(fuzzyMatchScore('zzz', 'gpt-5.4')).toBeNull();

    expect(bestFuzzyScore('ompi', ['Oh My Pi', 'omp'])).not.toBeNull();
    expect(bestFuzzyScore('nope', ['Codex', 'Claude Code'])).toBeNull();
  });

  it('resolves supported models per harness preferring live worker catalog and placing defaultModel first', () => {
    const liveReported = [
      {
        id: 'gpt-6.3-astra',
        displayName: 'GPT-6.3-Astra',
        isDefault: true,
        reasoningEfforts: ['low', 'medium', 'high', 'xhigh', 'max', 'ultra', 'persistent'],
        defaultReasoningEffort: 'medium',
      },
      {
        id: 'gpt-6.2-sol',
        displayName: 'GPT-6.2-Sol',
        isDefault: false,
        reasoningEfforts: ['low', 'medium', 'high', 'xhigh', 'max', 'ultra'],
        defaultReasoningEffort: 'low',
      },
      {
        id: 'gpt-6-luna',
        displayName: 'GPT-6-Luna',
        isDefault: false,
        reasoningEfforts: ['low', 'medium', 'high', 'xhigh', 'max'],
        defaultReasoningEffort: 'medium',
      },
    ];
    const codexLive = getSupportedModelsForHarness(
      'codex',
      undefined,
      ['codex-custom-rtl'],
      liveReported,
    );
    expect(codexLive.map((m) => m.id)).toEqual([
      'gpt-6.3-astra',
      'gpt-6.2-sol',
      'gpt-6-luna',
    ]);
    expect(codexLive[0]?.isDefault).toBe(true);
    expect(codexLive[0]?.displayName).toBe('GPT-6.3-Astra');

    // No fake fallback models when worker reports none.
    expect(getSupportedModelsForHarness('codex')).toEqual([]);
    expect(getSupportedModelsForHarness('claude', 'claude-opus-4.5')).toEqual([]);
  });

  it('returns only worker-reported thinking effort options with no fake fallback', () => {
    const liveReported = [
      {
        id: 'gpt-6.3-astra',
        reasoningEfforts: ['low', 'medium', 'high', 'xhigh', 'max', 'ultra', 'persistent'],
        defaultReasoningEffort: 'medium',
      },
      {
        id: 'gpt-6-luna',
        reasoningEfforts: ['low', 'medium', 'high', 'xhigh', 'max'],
        defaultReasoningEffort: 'medium',
      },
    ];
    const astraEfforts = getThinkingEffortsForModel('codex', 'gpt-6.3-astra', liveReported);
    expect(astraEfforts.map((e) => e.value)).toEqual([
      'low',
      'medium',
      'high',
      'xhigh',
      'max',
      'ultra',
      'persistent',
    ]);
    expect(astraEfforts.find((e) => e.isRecommended)?.value).toBe('medium');

    const lunaEfforts = getThinkingEffortsForModel('codex', 'gpt-6-luna', liveReported);
    expect(lunaEfforts.map((e) => e.value)).toEqual(['low', 'medium', 'high', 'xhigh', 'max']);

    expect(getThinkingEffortsForModel('agy', 'gemini-4-carbon-high')).toEqual([]);
    expect(getThinkingEffortsForModel('omp', 'gemini-4-carbon')).toEqual([]);
    expect(getThinkingEffortsForModel('omp', 'gemini-3.5-flash-lite')).toEqual([]);
  });

  it('orders New Thread vs Thread Reply root @ completion groups accurately', () => {
    const mockIdentities: Identity[] = [
      {
        address: 'alice@laptop',
        name: 'alice',
        site: 'laptop',
        kind: 'human',
        displayName: 'Alice',
        role: 'Lead',
        status: 'online',
      },
      {
        address: 'bob@laptop',
        name: 'bob',
        site: 'laptop',
        kind: 'human',
        displayName: 'Bob',
        role: 'Engineer',
        status: 'online',
      },
      {
        address: 'dave@eu-gpu',
        name: 'dave',
        site: 'eu-gpu',
        kind: 'human',
        displayName: 'Dave',
        role: 'GPU Lead',
        status: 'online',
      },
      {
        address: 'codex-42@laptop',
        name: 'codex-42',
        site: 'laptop',
        kind: 'agent',
        displayName: 'Codex 42',
        role: 'Agent',
        harness: 'codex',
        model: 'gpt-5.4',
        originThreadId: 'th-42',
        originThreadIid: 42,
        status: 'online',
      },
      {
        address: 'gemini-41@eu-gpu',
        name: 'gemini-41',
        site: 'eu-gpu',
        kind: 'agent',
        displayName: 'Gemini 41',
        role: 'Agent',
        harness: 'omp',
        model: 'gemini-2.5-pro',
        originThreadId: 'th-41',
        originThreadIid: 41,
        status: 'online',
      },
    ];

    // New Thread: Create -> Humans (no agents from previous/other threads)
    const newThreadRes = buildRootMentionGroups({
      query: '',
      identities: mockIdentities,
      viewer: 'alice@laptop',
      localSite: 'laptop',
      originThread: null,
      createKeywords: ['create new agent'],
    });
    expect(newThreadRes.groups.map((g) => g.map((e) => e.key))).toEqual([
      ['create'],
      ['human:bob@laptop', 'human:dave@eu-gpu', 'human:alice@laptop'],
    ]);
    expect(newThreadRes.bestActiveKey).toBe('create');

    // Thread Reply: Thread Attendees -> Create -> Other Humans (agents in other threads omitted)
    const mockThread: Thread = {
      id: 'th-42',
      iid: 42,
      projectId: null,
      hostSite: 'laptop',
      title: 'Thread 42',
      status: 'open',
      starter: 'alice@laptop',
      createdAt: '2026-12-23T00:00:00Z',
      updatedAt: '2026-12-23T00:00:00Z',
      summaryAgent: null,
      summary: '',
      summaryUpdatedAt: null,
      participants: [
        { address: 'alice@laptop', subscribed: true },
        { address: 'bob@laptop', subscribed: true },
        { address: 'codex-42@laptop', subscribed: true },
      ],
      items: [
        {
          type: 'post',
          id: 'p1',
          seq: 1,
          author: 'bob@laptop',
          createdAt: '2026-12-23T00:00:00Z',
          inReplyTo: null,
          body: 'hi',
          mentions: [],
          attachments: [],
          triggeredRuns: [],
        },
        {
          type: 'post',
          id: 'p2',
          seq: 2,
          author: 'codex-42@laptop',
          createdAt: '2026-12-23T00:01:00Z',
          inReplyTo: 1,
          body: 'done',
          mentions: [],
          attachments: [],
          triggeredRuns: [],
        },
      ],
    };

    const replyRes = buildRootMentionGroups({
      query: '',
      identities: mockIdentities,
      viewer: 'alice@laptop',
      localSite: 'laptop',
      originThread: mockThread,
      createKeywords: ['create new agent'],
    });
    expect(replyRes.groups.map((g) => g.map((e) => e.key))).toEqual([
      ['agent:codex-42@laptop', 'human:bob@laptop', 'human:alice@laptop'],
      ['create'],
      ['human:dave@eu-gpu'],
    ]);
    expect(replyRes.bestActiveKey).toBe('agent:codex-42@laptop');
  });
});
