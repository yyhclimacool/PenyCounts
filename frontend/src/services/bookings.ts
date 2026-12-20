import type { CreateTransactionPayload, TransactionListFilters } from './transactions';
import { list } from './transactions';
import { api } from './api';
import type { Transaction } from '@/types';

export interface Candidate {
  id: string;
  date: string;
  time: string;
  currency: string;
  amount: string;
  author: string;
  note: string | null;
}

export interface BookingItem {
  entry: CreateTransactionPayload;
  gift: { occasion: string; person_name: string } | null;
  merchant: string | null;
  rule_applied: boolean;
  suggested: boolean;
  duplicate: Candidate | null;
  similar_line: number | null;
  transaction_id: string | null;
  revision: number | null;
  undone: boolean;
}

export interface Booking {
  id: string;
  version: number;
  state: 'pending' | 'recorded' | 'cancelled' | 'undone';
  items: BookingItem[];
}

export type Action =
  | { action: 'edit'; index: number; entry: CreateTransactionPayload }
  | { action: 'remove'; index: number }
  | { action: 'confirm'; allow_duplicates: number[] }
  | { action: 'cancel' }
  | { action: 'undo'; index?: number };

export interface LedgerLink {
  label: string;
  filters: TransactionListFilters;
}

export function ledgerUrl(filters: TransactionListFilters) {
  const params = new URLSearchParams({ from: 'ai' });
  for (const [key, value] of Object.entries(filters)) {
    if (value != null && value !== '') params.set(key, String(value));
  }
  return '/transactions?' + params;
}

export async function change(batch: Booking, action: Action) {
  const response = await api.post<Booking>('/ai/bookings/' + batch.id, {
    version: batch.version, ...action,
  });
  return response.data;
}

export async function findDuplicate(entry: CreateTransactionPayload) {
  return (await api.post<Candidate | null>('/ai/duplicates', entry)).data;
}

// Resolve cards in bounded pages instead of fetching each transaction separately.
export async function getLiveEntries(ids: string[], signal: AbortSignal) {
  const entries = new Map<string, Transaction>();
  for (let i = 0; i < ids.length; i += 100) {
    const page = await list({ ids: ids.slice(i, i + 100).join(','), per_page: 100 }, signal);
    for (const entry of page.data) entries.set(entry.id, entry);
  }
  return entries;
}

export interface MerchantRule {
  id: string;
  merchant: string;
  type: 'income' | 'expense';
  category_id: string;
  subcategory_id: string | null;
}

export async function listRules(signal: AbortSignal) {
  return (await api.get<MerchantRule[]>('/ai/merchant-rules', { signal })).data;
}

export async function remember(merchant: string, category_id: string, subcategory_id?: string | null) {
  return (await api.put<MerchantRule>('/ai/merchant-rules', { merchant, category_id, subcategory_id })).data;
}

export async function forget(id: string) {
  await api.delete('/ai/merchant-rules/' + id);
}
