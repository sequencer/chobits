import { useEffect, useRef, useState } from 'react';
import { useStudio } from '../../api/studioContext';
import { Avatar } from '../../components/Avatar';
import { IdentityBadge } from '../../components/IdentityBadge';
import { useI18n, useSliceT } from '../../i18n';
import { SHELL_MESSAGES } from '../../i18n/shellMessages';
import { formatVisibleAddress } from '../../lib/identityPrettifier';
import type { ProjectPermission } from '../../types/models';

export function NewProjectModal() {
  const { tc } = useI18n();
  const t = useSliceT(SHELL_MESSAGES);
  const {
    viewer,
    identities,
    newProjectModalOpen,
    setNewProjectModalOpen,
    createProject,
    openProjectDashboard,
  } = useStudio();

  const [name, setName] = useState('');
  const [description, setDescription] = useState('');
  const [memberPermissions, setMemberPermissions] = useState<
    Record<string, ProjectPermission>
  >({});
  const nameInputRef = useRef<HTMLInputElement | null>(null);

  useEffect(() => {
    if (!newProjectModalOpen) return;

    setName('');
    setDescription('');
    setMemberPermissions({});

    const timer = window.setTimeout(() => {
      nameInputRef.current?.focus();
    }, 0);
    return () => window.clearTimeout(timer);
  }, [newProjectModalOpen]);

  useEffect(() => {
    if (!newProjectModalOpen) return;
    const handleKeyDown = (e: KeyboardEvent) => {
      if (e.key === 'Escape') {
        setNewProjectModalOpen(false);
      }
    };
    document.addEventListener('keydown', handleKeyDown);
    return () => document.removeEventListener('keydown', handleKeyDown);
  }, [newProjectModalOpen, setNewProjectModalOpen]);

  if (!newProjectModalOpen) return null;

  const candidateIdentities = identities.filter((id) => id.address !== viewer);

  const toggleMember = (address: string) => {
    setMemberPermissions((prev) => {
      const next = { ...prev };
      if (next[address]) {
        delete next[address];
      } else {
        next[address] = 'talk';
      }
      return next;
    });
  };

  const setPermission = (address: string, permission: ProjectPermission) => {
    setMemberPermissions((prev) => ({
      ...prev,
      [address]: permission,
    }));
  };

  const handleSubmit = () => {
    const trimmedName = name.trim() || t('newProjectDefaultName');
    const initialMembers = Object.entries(memberPermissions).map(
      ([address, permission]) => ({
        address,
        permission,
      }),
    );

    const createdId = createProject({
      name: trimmedName,
      description: description.trim(),
      initialMembers,
    });

    setNewProjectModalOpen(false);
    if (createdId) {
      openProjectDashboard(createdId);
    }
  };

  return (
    <div
      className="overlay center"
      role="dialog"
      aria-modal="true"
      aria-labelledby="newProjectModalTitle"
      onClick={(e) => {
        if (e.target === e.currentTarget) {
          setNewProjectModalOpen(false);
        }
      }}
    >
      <div className="modal" style={{ maxWidth: 540 }}>
        <div className="modal-head">
          <strong id="newProjectModalTitle">{t('newProjectModalTitle')}</strong>
          <button
            type="button"
            className="btn-sm"
            onClick={() => setNewProjectModalOpen(false)}
          >
            {tc('close')}
          </button>
        </div>

        <div className="modal-body">
          <label style={{ display: 'flex', flexDirection: 'column', gap: 4 }}>
            <span style={{ fontSize: 12, fontWeight: 600 }}>
              {t('newProjectNameLabel')}
            </span>
            <input
              ref={nameInputRef}
              type="text"
              value={name}
              onChange={(e) => setName(e.target.value)}
              onKeyDown={(e) => {
                if ((e.ctrlKey || e.metaKey) && e.key === 'Enter') {
                  e.preventDefault();
                  handleSubmit();
                }
              }}
              placeholder={t('newProjectNamePlaceholder')}
              style={{ padding: '7px 10px' }}
            />
          </label>

          <label style={{ display: 'flex', flexDirection: 'column', gap: 4 }}>
            <span style={{ fontSize: 12, fontWeight: 600 }}>
              {t('newProjectDescLabel')}{' '}
              <span style={{ fontWeight: 400, color: 'var(--text-muted)' }}>
                {t('optionalTag')}
              </span>
            </span>
            <textarea
              rows={2}
              value={description}
              onChange={(e) => setDescription(e.target.value)}
              placeholder={t('newProjectDescPlaceholder')}
              style={{ padding: '8px 10px' }}
            />
          </label>

          <div style={{ display: 'flex', flexDirection: 'column', gap: 6 }}>
            <span style={{ fontSize: 12, fontWeight: 600 }}>
              {t('newProjectMembersLabel')}{' '}
              <span style={{ fontWeight: 400, color: 'var(--text-muted)' }}>
                {t('newProjectMembersHint')}
              </span>
            </span>

            <div
              style={{
                maxHeight: 210,
                overflowY: 'auto',
                border: '1px solid var(--border)',
                borderRadius: 6,
                background: 'var(--bg-subtle)',
                padding: 6,
                display: 'flex',
                flexDirection: 'column',
                gap: 4,
              }}
            >
              {candidateIdentities.map((identity) => {
                const selectedPerm = memberPermissions[identity.address];
                const isSelected = selectedPerm !== undefined;

                return (
                  <div
                    key={identity.address}
                    className="gl-sub-row"
                    style={{ padding: '5px 8px' }}
                  >
                    <label
                      style={{
                        display: 'flex',
                        alignItems: 'center',
                        gap: 8,
                        minWidth: 0,
                        flex: 1,
                        cursor: 'pointer',
                        border: 'none',
                        background: 'transparent',
                      }}
                    >
                      <input
                        type="checkbox"
                        checked={isSelected}
                        onChange={() => toggleMember(identity.address)}
                      />
                      <Avatar address={identity.address} size="xs" disablePopover />
                      <IdentityBadge address={identity.address} disablePopover />
                    </label>

                    {isSelected && (
                      <select
                        aria-label={t('newProjectMemberPermAria', {
                          address: formatVisibleAddress(identity.address),
                        })}
                        className="gl-policy-select"
                        value={selectedPerm}
                        onChange={(e) =>
                          setPermission(
                            identity.address,
                            e.target.value as ProjectPermission,
                          )
                        }
                      >
                        <option value="admin">{tc('permAdmin')}</option>
                        <option value="talk">{tc('permTalk')}</option>
                        <option value="read">{tc('permRead')}</option>
                      </select>
                    )}
                  </div>
                );
              })}
            </div>
          </div>

          <div style={{ display: 'flex', justifyContent: 'flex-end', gap: 8 }}>
            <button type="button" onClick={() => setNewProjectModalOpen(false)}>
              {tc('cancel')}
            </button>
            <button type="button" className="btn-confirm" onClick={handleSubmit}>
              {t('newProjectSubmitBtn')}
            </button>
          </div>
        </div>
      </div>
    </div>
  );
}
