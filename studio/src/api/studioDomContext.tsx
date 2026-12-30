import { createContext, useCallback, useContext, useMemo, useRef } from 'react';
import type { ReactNode, RefObject } from 'react';

export interface StudioDomContextValue {
  scrollContainerRef: RefObject<HTMLElement | null>;
  registerScrollContainer: (el: HTMLElement | null) => void;
  centerContainerRef: RefObject<HTMLElement | null>;
  registerCenterContainer: (el: HTMLElement | null) => void;
  chatRootRef: RefObject<HTMLElement | null>;
  registerChatRoot: (el: HTMLElement | null) => void;
  composerTextareaRef: RefObject<HTMLTextAreaElement | null>;
  registerComposerTextarea: (el: HTMLTextAreaElement | null) => void;
  consumeComposerFocusRequest: (threadId: string, nonce: number) => boolean;
}

const NOOP_REGISTER = () => {};
const NOOP_CONSUME_FOCUS = () => false;

const FALLBACK_DOM_CONTEXT: StudioDomContextValue = {
  scrollContainerRef: { current: null },
  registerScrollContainer: NOOP_REGISTER,
  centerContainerRef: { current: null },
  registerCenterContainer: NOOP_REGISTER,
  chatRootRef: { current: null },
  registerChatRoot: NOOP_REGISTER,
  composerTextareaRef: { current: null },
  registerComposerTextarea: NOOP_REGISTER,
  consumeComposerFocusRequest: NOOP_CONSUME_FOCUS,
};

const StudioDomContext = createContext<StudioDomContextValue>(FALLBACK_DOM_CONTEXT);

export function StudioDomProvider({ children }: { children: ReactNode }) {
  const scrollContainerRef = useRef<HTMLElement | null>(null);
  const centerContainerRef = useRef<HTMLElement | null>(null);
  const chatRootRef = useRef<HTMLElement | null>(null);
  const composerTextareaRef = useRef<HTMLTextAreaElement | null>(null);
  const consumedComposerFocusRef = useRef<Map<string, number>>(new Map());

  const registerScrollContainer = useCallback((el: HTMLElement | null) => {
    scrollContainerRef.current = el;
  }, []);

  const registerCenterContainer = useCallback((el: HTMLElement | null) => {
    centerContainerRef.current = el;
  }, []);

  const registerChatRoot = useCallback((el: HTMLElement | null) => {
    chatRootRef.current = el;
  }, []);

  const registerComposerTextarea = useCallback((el: HTMLTextAreaElement | null) => {
    composerTextareaRef.current = el;
  }, []);

  const consumeComposerFocusRequest = useCallback((threadId: string, nonce: number): boolean => {
    if (nonce <= 0) return false;
    const lastConsumed = consumedComposerFocusRef.current.get(threadId) ?? 0;
    if (nonce <= lastConsumed) return false;
    consumedComposerFocusRef.current.set(threadId, nonce);
    return true;
  }, []);

  const value = useMemo<StudioDomContextValue>(
    () => ({
      scrollContainerRef,
      registerScrollContainer,
      centerContainerRef,
      registerCenterContainer,
      chatRootRef,
      registerChatRoot,
      composerTextareaRef,
      registerComposerTextarea,
      consumeComposerFocusRequest,
    }),
    [
      consumeComposerFocusRequest,
      registerChatRoot,
      registerCenterContainer,
      registerComposerTextarea,
      registerScrollContainer,
    ],
  );

  return <StudioDomContext.Provider value={value}>{children}</StudioDomContext.Provider>;
}

export function useStudioDom(): StudioDomContextValue {
  return useContext(StudioDomContext);
}
