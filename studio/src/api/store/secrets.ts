import { recordMintedSecretLeases } from '../../lib/secretLeaseTokens';
import { upsertById } from '../studioHelpers';
import * as api from '../httpClient';
import type { StudioApi } from '../studioContext';
import { runCatch, type ActionServices } from './services';

type Dependencies = Pick<ActionServices, 'setSecrets'>;

export function createSecretActions({ setSecrets }: Dependencies) {
  const refreshSecretsBg = () => {
    void api.fetchUserSecrets().then((l) => { if (Array.isArray(l)) setSecrets(l); }).catch((err) => {
      console.warn('Failed to refresh secrets:', err);
    });
  };

  return {
    refreshUserSecrets: refreshSecretsBg,
    createUserSecret: (input) => runCatch(async () => {
      const secret = await api.apiCreateUserSecret(input);
      setSecrets((p) => upsertById(p, secret).sort((a, b) => a.name.localeCompare(b.name)));
      return { secret };
    }),
    updateUserSecret: (secretId, patch) => runCatch(async () => {
      const secret = await api.apiUpdateUserSecret(secretId, patch);
      setSecrets((p) => p.map((s) => (s.id === secret.id ? secret : s)).sort((a, b) => a.name.localeCompare(b.name)));
      return { secret };
    }),
    deleteUserSecret: (secretId) => runCatch(async () => { await api.apiDeleteUserSecret(secretId); setSecrets((p) => p.filter((s) => s.id !== secretId)); return { deleted: true }; }),
    fetchUserSecretAccesses: (secretId) => runCatch(async () => ({ detail: await api.fetchUserSecretAccesses(secretId) })),
    mintSecretLeases: (input) => runCatch(async () => { const leases = await api.apiMintSecretLeases(input); recordMintedSecretLeases(input.threadId ?? null, leases); refreshSecretsBg(); return { leases }; }),
    revokeSecretLease: (leaseId) => runCatch(async () => { const lease = await api.apiRevokeSecretLease(leaseId); refreshSecretsBg(); return { lease }; }),
  } satisfies Partial<StudioApi>;
}
