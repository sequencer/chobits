import { createContext } from 'react';

// Only the static showcase supplies a resolver. Live Studio always redeems a gateway ticket.
export const StaticPreviewContext = createContext<((id: string) => string) | null>(null);
