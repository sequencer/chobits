import { sameIdentity } from '../../lib/identity';
import type { ResourceShare } from '../../types/models';
import { getSameSiteShareTargetsHelper } from '../studioPermissions';
import { computeExpiryIso, nowTime, shortHex } from '../studioHelpers';
import * as api from '../httpClient';
import type { StudioApi } from '../studioContext';
import type { ReadState, ActionServices } from './services';

type Dependencies = Pick<ActionServices,
  | 'connected' | 'formatActionError' | 'setResourceShares'
> & ReadState<'identities' | 'resourceShares' | 'viewer'>;

export function createResourceActions({
  read, connected, formatActionError, setResourceShares,
}: Dependencies) {
  return {
    async grantResourceShare(resourceAddress, granteeAddress) {
      const cur = read();
      if (!getSameSiteShareTargetsHelper(cur.identities, cur.viewer).some((t) => t.address === granteeAddress) || cur.resourceShares.some((s) => s.resourceAddress === resourceAddress && s.granteeAddress === granteeAddress)) return {};
      const tempId = `share-${shortHex(6)}`;
      const createdAt = nowTime();
      const localShare: ResourceShare = { id: tempId, resourceAddress, grantorAddress: cur.viewer, granteeAddress, policy: 'permanent', active: true, createdAt, updatedAt: createdAt };
      if (!connected) {
        setResourceShares((p) => [...p, localShare]);
        return {};
      }
      try {
        const srv = await api.apiCreateResourceShare({ resourceAddress, granteeAddress });
        const nextShare = srv?.id ? srv : localShare;
        setResourceShares((p) => (p.some((s) => s.id === nextShare.id) ? p.map((s) => (s.id === nextShare.id ? nextShare : s)) : [...p, nextShare]));
        return {};
      } catch (err) {
        return { error: formatActionError(err) };
      }
    },
    async setResourceSharePolicy(resourceAddress, granteeAddress, policy) {
      const v = read().viewer;
      const updatedAt = nowTime();
      const expiresAt = computeExpiryIso(policy);
      const active = policy !== 'always_ask';
      const tempId = `share-${shortHex(6)}`;
      const matchShare = (s: ResourceShare, g: string, r: string, t: string) => sameIdentity(s.resourceAddress, r) && sameIdentity(s.grantorAddress, g) && sameIdentity(s.granteeAddress, t);
      const applyLocal = () => setResourceShares((p) => {
        const idx = p.findIndex((s) => matchShare(s, v, resourceAddress, granteeAddress));
        return idx === -1 ? [...p, { id: tempId, resourceAddress, grantorAddress: v, granteeAddress, policy, expiresAt, active, createdAt: updatedAt, updatedAt }] : p.map((s, i) => (i === idx ? { ...s, policy, expiresAt, active, updatedAt } : s));
      });
      if (!connected) {
        applyLocal();
        return {};
      }
      try {
        const srv = await api.apiSetResourceSharePolicy({ resourceAddress, granteeAddress, policy });
        if (srv?.id) {
          setResourceShares((p) => {
            const idx = p.findIndex((s) => matchShare(s, srv.grantorAddress, srv.resourceAddress, srv.granteeAddress));
            return idx === -1 ? [...p, srv] : p.map((s, i) => (i === idx ? srv : s));
          });
        } else {
          applyLocal();
        }
        return {};
      } catch (err) {
        return { error: formatActionError(err) };
      }
    },
    async revokeResourceShare(shareId) {
      if (connected) {
        try {
          await api.apiDeleteResourceShare(shareId);
        } catch (err) {
          return { error: formatActionError(err) };
        }
      }
      setResourceShares((prev) => prev.filter((s) => s.id !== shareId));
      return {};
    },
  } satisfies Partial<StudioApi>;
}
