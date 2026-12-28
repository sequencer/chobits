import { configureCompletion } from '../httpClient';
import type { StudioApi } from '../studioContext';
import type { ActionServices } from './services';
import { createAccountActions } from './accounts';
import { createActivityActions } from './activity';
import { createAgentActions } from './agents';
import { createApprovalActions } from './approvals';
import { createComposerActions } from './composer';
import { createCronjobActions } from './cronjobs';
import { createFuseActions } from './fuse';
import { createNavigationActions } from './navigation';
import { createParticipantActions } from './participants';
import { createPostHistoryActions } from './postHistory';
import { createProjectActions } from './projects';
import { createResourceActions } from './resources';
import { createRunActions } from './runs';
import { createSecretActions } from './secrets';
import { createShellActions } from './shell';
import { createThreadActions } from './threads';
import { createWikiActions } from './wiki';
import { createWorkspaceActions } from './workspace';

export function createStudioActions(services: ActionServices): StudioApi {
  return {
    async configureCompletion(change) {
      const result = await configureCompletion(change);
      services.setCompletionModel(result.completionModel);
    },
    ...createAccountActions(services),
    ...createActivityActions(services),
    ...createAgentActions(services),
    ...createApprovalActions(services),
    ...createComposerActions(services),
    ...createCronjobActions(services),
    ...createFuseActions(services),
    ...createNavigationActions(services),
    ...createParticipantActions(services),
    ...createPostHistoryActions(services),
    ...createProjectActions(services),
    ...createResourceActions(services),
    ...createRunActions(services),
    ...createSecretActions(services),
    ...createShellActions(services),
    ...createThreadActions(services),
    ...createWikiActions(services),
    ...createWorkspaceActions(services),
  };
}
