// @vitest-environment happy-dom
import '../../lib/carbonSetup';
import { act } from 'react';
import { createRoot, type Root } from 'react-dom/client';
import { afterEach, describe, expect, it, vi } from 'vitest';
import type { AncestorHoldWarningDetails } from '../../api/httpClient';
import {
  StudioStoreContext,
  type MailGateDecisionResult,
  type StudioApi,
  type StudioContextValue,
} from '../../api/studioContext';
import { I18nProvider } from '../../i18n';
import type { MailGateHold } from '../../types/models';
import { MailGateHoldCard } from './MailGateHoldCard';

(globalThis as { IS_REACT_ACT_ENVIRONMENT?: boolean }).IS_REACT_ACT_ENVIRONMENT = true;

function makeHold(): MailGateHold {
  return {
    id: 'hold-main',
    direction: 'inbound',
    messageId: 'msg-main',
    threadId: 'th-26',
    triggeredBySeq: 60,
    sender: 'sequencer@local',
    senderHarness: 'human',
    senderSite: 'local',
    recipient: 'agy-delta@local',
    recipientHarness: 'agy',
    recipientSite: 'local',
    scope: 'local',
    reason: 'Ancestor correspondence in reply chain awaits approval',
    payloadPreview: '@agy-delta please review',
    attachmentPaths: [],
    status: 'pending',
    createdAt: '2026-12-26T07:42:33Z',
    revision: 1,
    contentHash: 'hash-main',
    recipientsHash: 'recip-main',
    attachmentsHash: 'att-main',
    approvers: ['sequencer@local'],
  };
}

function makeAncestorConflict(holdIds: string[]): AncestorHoldWarningDetails {
  return {
    code: 'unapproved_ancestor_holds',
    requires_confirmation: true,
    target_hold_id: 'hold-main',
    conversation_address: 'agy-delta@local',
    ancestor_holds: holdIds.map((id, idx) => ({
      hold_id: id,
      direction: 'inbound',
      origin_site: 'local',
      message_id: `studio-ctx-th-26-seq${54 + idx * 2}`,
      thread_id: 'th-26',
      triggered_by_seq: 54 + idx * 2,
      sender: 'agy-solar@local',
      revision: 1,
      content_hash: `hash-${id}`,
      recipients_hash: `recip-${id}`,
      attachments_hash: `att-${id}`,
      reason: 'Unseen Thread context post requires Mail Gate approval',
      payload_preview: `Context post ${id}`,
    })),
  };
}

function renderCard(
  decideMailGateHold: StudioApi['decideMailGateHold'],
) {
  const container = document.createElement('div');
  document.body.appendChild(container);
  const root = createRoot(container);

  const actions = {
    decideMailGateHold,
    openThread: vi.fn(),
    openAttachmentInEditor: vi.fn(),
  } as unknown as StudioApi;

  const state = {
    canDecideMailHold: () => true,
    getIdentity: () => undefined,
    identityPopover: null,
    identities: [],
    identitiesByAddress: new Map(),
  } as unknown as StudioContextValue;

  const store = {
    getSnapshot: () => state,
    subscribe: () => () => {},
    actions,
  };

  act(() => {
    root.render(
      <I18nProvider>
        <StudioStoreContext.Provider value={store}>
          <MailGateHoldCard hold={makeHold()} canDecide variant="thread" />
        </StudioStoreContext.Provider>
      </I18nProvider>,
    );
  });

  return { container, root };
}

describe('MailGateHoldCard ancestor conflict recovery', () => {
  const mounted: Array<{ container: HTMLElement; root: Root }> = [];

  afterEach(() => {
    while (mounted.length > 0) {
      const item = mounted.pop()!;
      act(() => item.root.unmount());
      item.container.remove();
    }
  });

  it('resets stale ancestor conflict UI on error and sends fresh server bindings on re-approval', async () => {
    const responses: MailGateDecisionResult[] = [
      { ok: false, conflict: makeAncestorConflict(['anc-1', 'anc-old']) },
      { ok: false, error: 'Confirmed ancestor hold list is stale or incomplete' },
      { ok: false, conflict: makeAncestorConflict(['anc-1', 'anc-new']) },
      { ok: true },
    ];
    const decideMock = vi.fn<StudioApi['decideMailGateHold']>(
      async () => responses.shift() ?? { ok: true },
    );
    const view = renderCard(decideMock);
    mounted.push(view);

    const clickButtonContaining = async (labelPart: string) => {
      const btn = Array.from(view.container.querySelectorAll('button')).find((b) =>
        b.textContent?.includes(labelPart),
      );
      expect(btn, `expected button matching "${labelPart}"`).toBeTruthy();
      await act(async () => {
        btn!.click();
      });
    };

    // 1. Approve -> confirm approve -> gets 409 with ['anc-1', 'anc-old']
    await clickButtonContaining('批准');
    await clickButtonContaining('确认批准');
    expect(view.container.querySelector('.cb-hold-conflict')).toBeTruthy();

    // 2. Confirm ancestors -> fails with stale conflict error -> conflict UI resets while error stays visible
    await clickButtonContaining('确认并继续放行');
    expect(view.container.querySelector('.cb-hold-conflict')).toBeNull();
    expect(view.container.textContent).toContain('Confirmed ancestor hold list is stale or incomplete');

    // 3. Re-approve -> gets fresh ['anc-1', 'anc-new'] -> confirm sends ONLY fresh bindings (no stale 'anc-old')
    await clickButtonContaining('批准');
    await clickButtonContaining('确认批准');
    await clickButtonContaining('确认并继续放行');

    expect(decideMock).toHaveBeenCalledTimes(4);
    expect(decideMock.mock.calls[3]?.[3]).toEqual({
      confirmAncestorApproval: true,
      confirmedAncestorHolds: [
        {
          hold_id: 'anc-1',
          revision: 1,
          content_hash: 'hash-anc-1',
          recipients_hash: 'recip-anc-1',
          attachments_hash: 'att-anc-1',
        },
        {
          hold_id: 'anc-new',
          revision: 1,
          content_hash: 'hash-anc-new',
          recipients_hash: 'recip-anc-new',
          attachments_hash: 'att-anc-new',
        },
      ],
      confirmRejectedAncestors: false,
    });
  });
});
