import { memo } from 'react';
import type { Thread } from '../../types/models';
import { ThreadParticipants } from './ThreadParticipants';
import './workbench.scss';

export interface ThreadInfoSidebarProps { thread: Thread }

export const ThreadInfoSidebar = memo(function ThreadInfoSidebar({ thread }: ThreadInfoSidebarProps) {
  return (
    <div className="cb-wb-stack">
      <ThreadParticipants thread={thread} />
    </div>
  );
});

export default ThreadInfoSidebar;
