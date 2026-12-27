import type { ResourceShare } from '../../types/models';
import { getSameSiteShareTargetsHelper, sameIdentity } from '../studioPermissions';
import { computeExpiryIso, nowTime, shortHex } from '../studioHelpers';
import * as api from '../httpClient';
import type { StudioApi } from '../studioContext';
import type { ReadState, ActionServices } from './services';

type Dependencies = Pick<ActionServices,
  | 'connected' | 'handleMutationFailure' | 'setResourceShares'
> & ReadState<'identities' | 'resourceShares' | 'viewer'>;

export function createResourceActions({
  read, connected, handleMutationFailure, setResourceShares,
}: Dependencies) {
  return {
    grantResourceShare(resourceAddress, granteeAddress) {
      const cur = read();
      if (!getSameSiteShareTargetsHelper(cur.identities, cur.viewer).some((t) => t.address === granteeAddress) || cur.resourceShares.some((s) => s.resourceAddress === resourceAddress && s.granteeAddress === granteeAddress)) return;
      const tempId = `share-${shortHex(6)}`;
      const createdAt = nowTime();
      setResourceShares((p) => [...p, { id: tempId, resourceAddress, grantorAddress: cur.viewer, granteeAddress, policy: 'permanent', active: true, createdAt, updatedAt: createdAt }]);
      if (connected) {
        void api.apiCreateResourceShare({ resourceAddress, granteeAddress })
          .then((srv) => { if (srv?.id) setResourceShares((p) => p.map((s) => (s.id === tempId ? srv : s))); })
          .catch((err) => handleMutationFailure(err));
      }
    },
    setResourceSharePolicy(resourceAddress, granteeAddress, policy) {
      const v = read().viewer;
      const updatedAt = nowTime();
      const expiresAt = computeExpiryIso(policy);
      const active = policy !== 'always_ask';
      const tempId = `share-${shortHex(6)}`;
      const matchShare = (s: ResourceShare, g: string, r: string, t: string) => sameIdentity(s.resourceAddress, r) && sameIdentity(s.grantorAddress, g) && sameIdentity(s.granteeAddress, t);
      setResourceShares((p) => {
        const idx = p.findIndex((s) => matchShare(s, v, resourceAddress, granteeAddress));
        return idx === -1 ? [...p, { id: tempId, resourceAddress, grantorAddress: v, granteeAddress, policy, expiresAt, active, createdAt: updatedAt, updatedAt }] : p.map((s, i) => (i === idx ? { ...s, policy, expiresAt, active, updatedAt } : s));
      });
      if (connected) {
        void api.apiSetResourceSharePolicy({ resourceAddress, granteeAddress, policy }).then((srv) => {
          if (!srv?.id) return;
          setResourceShares((p) => { const idx = p.findIndex((s) => matchShare(s, srv.grantorAddress, srv.resourceAddress, srv.granteeAddress)); return idx === -1 ? [...p, srv] : p.map((s, i) => (i === idx ? srv : s)); });
        }).catch((err) => handleMutationFailure(err));
      }
    },
    revokeResourceShare(shareId) {
      setResourceShares((prev) => prev.filter((s) => s.id !== shareId));
      if (connected) {
        void api.apiDeleteResourceShare(shareId).catch((err) => handleMutationFailure(err));
      }
    },
  } satisfies Partial<StudioApi>;
}
