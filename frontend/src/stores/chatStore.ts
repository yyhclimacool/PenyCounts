import { create } from 'zustand';

import type { Booking } from '@/services/bookings';
import { useToast } from '@/hooks/useToast';
import type { ChatMessage } from '@/types';
import {
  chat as streamChat,
  clearChatHistory,
  getChatHistory,
} from '@/services/ai';
import { useAuthStore } from '@/stores/authStore';
import { useDataStore } from '@/stores/dataStore';

export interface ChatMessageUI extends ChatMessage {
  isStreaming?: boolean;
}

const TOOL_ACTION_LABELS: Record<string, string> = {
  create_transaction: '记账',
  update_transaction: '修改账单',
  delete_transaction: '删除账单',
  create_social_gift: '记录人情',
  update_social_gift: '修改人情',
  delete_social_gift: '删除人情',
};

let session = new AbortController();

function refreshLedger() {
  const data = useDataStore.getState();
  data.invalidateTransactions();
  data.invalidateMembers();
  data.invalidateSocialGifts();
}

interface ChatState {
  applyBooking: (booking: Booking, refresh: boolean) => void;
  messages: ChatMessageUI[];
  isOpen: boolean;
  isLoading: boolean;
  historyLoaded: boolean;

  setOpen: (open: boolean) => void;
  clearMessages: () => Promise<void>;
  loadHistory: () => Promise<void>;
  sendMessage: (text: string) => Promise<void>;
}

export const useChatStore = create<ChatState>((set, get) => ({
  messages: [],
  isOpen: false,
  isLoading: false,
  historyLoaded: false,

  setOpen: (isOpen) => set({ isOpen }),

  applyBooking: (booking, refresh) => {
    set((state) => ({
      messages: state.messages.map((msg) => msg.id === booking.id &&
        (msg.booking?.version ?? 0) < booking.version ? { ...msg, booking } : msg),
    }));
    if (refresh) refreshLedger();
  },

  clearMessages: async () => {
    if (get().isLoading) return;
    const { signal } = session;
    set({ isLoading: true });
    try {
      await clearChatHistory();
      if (signal.aborted) return;
      session.abort();
      session = new AbortController();
      set({ messages: [], historyLoaded: true, isLoading: false });
    } catch {
      if (signal.aborted) return;
      set({ isLoading: false });
      useToast.getState().toast({ title: '清空聊天记录失败', variant: 'destructive' });
    }
  },

  loadHistory: async () => {
    if (get().historyLoaded) return;
    const { signal } = session;
    set({ historyLoaded: true });
    try {
      const history = await getChatHistory(signal);
      if (signal.aborted) return;
      set((s) => {
        if (s.messages.length === 0) return { messages: history };
        const ids = new Set(s.messages.map((msg) => msg.id));
        return { messages: [...history.filter((msg) => !ids.has(msg.id)), ...s.messages] };
      });
    } catch {
      if (!signal.aborted) set({ historyLoaded: false });
    }
  },

  sendMessage: async (text) => {
    if (get().isLoading) return;
    const { signal } = session;
    set({ isLoading: true });

    const userMsg: ChatMessageUI = {
      id: crypto.randomUUID(),
      role: 'user',
      user_id: useAuthStore.getState().user?.id,
      content: text,
      created_at: new Date().toISOString(),
    };
    set((s) => ({ messages: [...s.messages, userMsg] }));

    const assistantMsg: ChatMessageUI = {
      id: crypto.randomUUID(),
      role: 'assistant',
      content: '',
      created_at: new Date().toISOString(),
      isStreaming: true,
    };
    set((s) => ({ messages: [...s.messages, assistantMsg] }));

    let full = '';

    const updateReply = (content: string) => {
      if (signal.aborted) return;
      set((state) => ({
        messages: state.messages.map((msg) => msg.id === assistantMsg.id ? { ...msg, content } : msg),
      }));
    };

    await streamChat(
      text,
      {
        requestId: userMsg.id,
        onDelta: (chunk) => {
          full += chunk;
          updateReply(full);
        },
        onToolResult: (data) => {
          if (signal.aborted) return;
          if (data.booking) {
            get().applyBooking(data.booking, data.booking.state === 'recorded');
            full = '';
            updateReply('');
          }
          const link = data.link;
          if (link) {
            set((state) => ({
              messages: state.messages.map((msg) => msg.id === userMsg.id
                ? { ...msg, ledger_links: [...(msg.ledger_links ?? []), link] } : msg),
            }));
          }
          if (data.summary) {
            refreshLedger();
            full += data.summary;
          } else if (data.error) {
            const action = (data.tool && TOOL_ACTION_LABELS[data.tool]) || '操作';
            full += '\n\n' + action + '失败 ' + data.error;
          }
          updateReply(full);
        },
        onError: (err) => updateReply([full, err.message].filter(Boolean).join('\n\n')),
        onDone: () => {
          if (signal.aborted) return;
          set((state) => ({
            isLoading: false,
            messages: state.messages.filter((msg) => msg.id !== assistantMsg.id || msg.content)
              .map((msg) => msg.id === assistantMsg.id ? { ...msg, isStreaming: false } : msg),
          }));
        },
      },
      signal,
    );
  },
}));

useAuthStore.subscribe((next, previous) => {
  if (next.user?.id === previous.user?.id &&
      next.user?.default_family_id === previous.user?.default_family_id) return;
  session.abort();
  session = new AbortController();
  useChatStore.setState(useChatStore.getInitialState());
});
