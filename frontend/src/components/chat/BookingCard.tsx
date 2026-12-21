import { useState } from 'react';
import { Check, CircleCheck, Clock3, Pencil, Undo2 } from 'lucide-react';
import { Link } from 'react-router';
import { Button } from '@/components/ui/button';
import { Input } from '@/components/ui/input';
import { useDataStore } from '@/stores/dataStore';
import { useChatStore } from '@/stores/chatStore';
import { useAuthStore } from '@/stores/authStore';
import { useToast } from '@/hooks/useToast';
import { formatCurrency } from '@/utils/format';
import type { Category, Transaction } from '@/types';
import type { CreateTransactionPayload } from '@/services/transactions';
import * as bookings from '@/services/bookings';
import { CategoryFields } from './CategoryFields';

type Entry = CreateTransactionPayload;
type CardProps = {
  batch: bookings.Booking;
  owner?: string;
  live?: Map<string, Transaction>;
  rules?: bookings.MerchantRule[];
  categories: Category[];
  failed: boolean;
};

function Editor({ entry, gift, categories, busy, onSave, onClose }: {
  entry: Entry;
  gift: boolean;
  categories: Category[];
  busy: boolean;
  onSave: (value: Entry) => void;
  onClose: () => void;
}) {
  const [draft, setDraft] = useState(entry);
  const [names, setNames] = useState(entry.members?.join('、') ?? '');
  return (
    <form className="space-y-2 py-2" onSubmit={(e) => {
      e.preventDefault();
      const members = names.split('、').map((n) => n.trim()).filter(Boolean);
      onSave({ ...draft, members: Array.from(new Set(members)) });
    }}>
      <label className="block">金额 · {draft.currency}
        <Input autoFocus required inputMode="decimal" pattern="[0-9]+([.][0-9]{1,2})?" value={draft.amount}
          onChange={(e) => setDraft({ ...draft, amount: e.target.value })} />
      </label>
      <div className="grid grid-cols-[1.4fr_1fr] gap-1.5">
        <Input className="min-w-0 px-1" aria-label="日期" type="date" required value={draft.date} onChange={(e) => setDraft({ ...draft, date: e.target.value })} />
        <Input className="min-w-0 px-1" aria-label="时间" type="time" required value={draft.time.slice(0, 5)} onChange={(e) => setDraft({ ...draft, time: e.target.value + ':00' })} />
      </div>
      {!gift && <CategoryFields categories={categories.filter((c) => c.type === draft.type)}
        category={draft.category_id} subcategory={draft.subcategory_id}
        onChange={(category_id, subcategory_id) => setDraft({ ...draft, category_id, subcategory_id })} />}
      <label className="block">{gift ? '人情对象' : '分摊人员 · 用顿号分隔'}
        <Input required={gift} value={names} onChange={(e) => setNames(e.target.value)} />
      </label>
      <label className="block">备注
        <Input value={draft.note ?? ''} onChange={(e) => setDraft({ ...draft, note: e.target.value || null })} />
      </label>
      <div className="flex gap-2">
        <Button size="sm" disabled={busy}>保存修改</Button>
        <Button size="sm" disabled={busy} type="button" variant="ghost" onClick={onClose}>取消修改</Button>
      </div>
    </form>
  );
}

function totals(items: bookings.BookingItem[], live?: Map<string, Transaction>) {
  const sums = new Map<string, { currency: string; amount: number; income: boolean }>();
  for (const item of items) {
    const row = item.transaction_id ? live?.get(item.transaction_id) : item.entry;
    if (!row || item.undone) continue;
    const key = row.currency + row.type;
    const current = sums.get(key) ?? { currency: row.currency, amount: 0, income: row.type === 'income' };
    current.amount += Math.round(Number(row.amount) * 100);
    sums.set(key, current);
  }
  return Array.from(sums.values(), (s) =>
    (s.income ? '收入 ' : '支出 ') + formatCurrency(s.amount / 100, s.currency)).join(' · ');
}

export function BookingCard({ batch, owner, categories, live, rules, failed }: CardProps) {
  const user = useAuthStore((s) => s.user);
  const [busy, setBusy] = useState(false);
  const [editing, setEditing] = useState<number | null>(null);
  const [allow, setAllow] = useState<number[]>([]);
  const [error, setError] = useState('');
  const pending = batch.state === 'pending';
  const mine = owner === user?.id;
  const items = batch.items;
  const multiple = items.length > 1;
  const needsReview = items.some((item, i) =>
    (item.duplicate || item.similar_line != null) && !allow.includes(i));
  const canUndoAll = items.every((item) => item.undone || (item.transaction_id &&
    live?.get(item.transaction_id)?.revision === item.revision));

  if (batch.state === 'cancelled' || batch.state === 'undone') {
    return <p className="text-xs text-muted-foreground">{batch.state === 'cancelled' ? '已取消，未入账' : '已撤销记账'}</p>;
  }

  async function act(action: bookings.Action) {
    if (action.action === 'undo' && action.index === undefined &&
        !window.confirm('撤销这批仍有效的账单？关联的人情记录也会同步撤销。')) return;
    setBusy(true);
    setError('');
    try {
      const next = await bookings.change(batch, action);
      const current = useAuthStore.getState().user;
      if (user?.id !== current?.id || user?.default_family_id !== current?.default_family_id) return;
      useChatStore.getState().applyBooking(next, !pending || next.state === 'recorded');
      if (action.action === 'confirm' && next.state === 'pending') {
        useToast.getState().toast({ title: '发现新的相似账单，请重新核对' });
      }
    } catch (err) {
      setError((err as { response?: { data?: { error?: string } } }).response?.data?.error ?? '请求未完成，请刷新后核对');
    } finally {
      setBusy(false);
    }
  }

  async function remember(name: string, category: string, sub?: string | null) {
    setError('');
    setBusy(true);
    try {
      await bookings.remember(name, category, sub);
      useDataStore.getState().invalidateRules();
      useToast.getState().toast({ title: '已记住「' + name + '」的分类，可在设置中修改' });
    } catch {
      setError('保存规则失败，请重试');
    } finally {
      setBusy(false);
    }
  }

  return (
    <section aria-label="记账卡片" className="overflow-hidden rounded-xl border bg-background text-sm shadow-sm">
      <header className="flex items-center gap-1.5 bg-muted/50 px-3 py-2 text-xs font-medium">
        {pending ? <Clock3 className="size-4 text-amber-600" /> : <CircleCheck className="size-4 text-emerald-600" />}
        {pending ? '待确认 · 未入账' : '已记账'}
        {multiple && <span className="ml-auto">{items.filter((i) => !i.undone && (!i.transaction_id || !live || live.has(i.transaction_id))).length} 笔</span>}
      </header>
      {failed && <p role="alert" className="p-2 text-xs text-destructive">最新账单或分类加载失败，请重新打开助手</p>}
      <div className="divide-y">
        {items.map((item, i) => {
          const txn = item.transaction_id ? live?.get(item.transaction_id) : undefined;
          if (item.undone || (item.transaction_id && live && !txn)) {
            return <p className="p-3 text-xs text-muted-foreground" key={i}>第 {i + 1} 笔已{item.undone ? '撤销' : '删除'}</p>;
          }
          const row = txn ?? item.entry;
          const changed = txn && txn.revision !== item.revision;
          const cat = categories.find((c) => c.id === row.category_id);
          const sub = cat?.subcategories?.find((s) => s.id === row.subcategory_id);
          const path = [cat?.name, sub?.name].filter(Boolean).join(' / ');
          const name = item.merchant;
          const rule = rules?.find((r) => r.merchant.toLowerCase() === name?.toLowerCase() && r.type === row.type);
          const learned = rule && rule.category_id === row.category_id && rule.subcategory_id === row.subcategory_id;
          const choice = item.previous_choice;
          const usual = categories.find((c) => c.id === choice?.category_id);
          const usualSub = usual?.subcategories?.find((s) => s.id === choice?.subcategory_id);
          const suggest = choice && !rule && usual && (!choice.subcategory_id || usualSub)
            && (choice.category_id !== row.category_id || choice.subcategory_id !== row.subcategory_id);
          const duplicate = item.duplicate;
          const canAct = mine && !changed && (pending || !!txn);
          return (
            <div className="space-y-1.5 p-3" key={i}>
              <div className="flex flex-wrap items-baseline justify-between gap-1">
                <span className="min-w-0 break-all font-medium">{multiple && (i + 1) + '. '}{row.note || name || cat?.name || '账单'}</span>
                <strong className={'tabular-nums ' + (row.type === 'income' ? 'text-income' : 'text-expense')}>
                  {row.type === 'income' ? '+' : '−'}{formatCurrency(row.amount, row.currency)}
                </strong>
              </div>
              <p className="text-xs text-muted-foreground">{row.date} {row.time.slice(0, 5)} · {path || '待核对分类'}</p>
              {item.gift && <div className="text-xs">关联人情 · {item.gift.occasion}</div>}
              {txn?.members?.map((m) => (
                <div className="flex justify-between gap-2 text-xs" key={m.id}>
                  <span className="break-all">{m.member_name}</span>
                  <span className="tabular-nums">{formatCurrency(m.share_amount, txn.currency)}</span>
                </div>
              ))}
              {pending && !!item.entry.members?.length && <p className="text-xs">人员 · {item.entry.members.join('、')}</p>}
              {pending && (duplicate || item.similar_line != null) && (
                <div className="space-y-1.5 rounded-lg bg-amber-500/10 p-2 text-xs leading-5">
                  <strong>可能重复</strong>
                  {duplicate && <p>已有 · {duplicate.date} {duplicate.time.slice(0, 5)} · {duplicate.author}<br />
                    {duplicate.note} {formatCurrency(duplicate.amount, duplicate.currency)}</p>}
                  {item.similar_line != null && <p>同批第 {item.similar_line + 1} 笔内容相似</p>}
                  {mine && <label className="flex items-center gap-2">
                    <input type="checkbox" checked={allow.includes(i)} disabled={busy} onChange={(e) =>
                      setAllow(e.target.checked ? [...allow, i] : allow.filter((n) => n !== i))} />
                    确实是另一笔，仍然新增
                  </label>}
                </div>
              )}
              {editing === i ? (
                <Editor entry={item.entry} categories={categories} gift={!!item.gift} busy={busy}
                  onSave={(entry) => act({ action: 'edit', index: i, entry })} onClose={() => setEditing(null)} />
              ) : (
                <div className="flex flex-wrap items-center gap-x-3 gap-y-1 pt-1 text-xs">
                  {canAct && <button disabled={busy} onClick={() => setEditing(i)} className="inline-flex items-center gap-1 py-1"><Pencil className="size-3" />修改</button>}
                  {canAct && !pending && <button disabled={busy} onClick={() => act({ action: 'undo', index: i })} className="inline-flex items-center gap-1 py-1"><Undo2 className="size-3" />撤销</button>}
                  {mine && pending && (multiple || duplicate) && <button disabled={busy} onClick={() => act({ action: 'remove', index: i })}>
                    {duplicate ? '使用已有记录' : '移除这笔'}
                  </button>}
                  {(item.transaction_id || duplicate) && <Link className="ml-auto py-1 text-primary underline underline-offset-4"
                    to={bookings.ledgerUrl({ ids: item.transaction_id ?? duplicate?.id })}
                    onClick={() => useChatStore.getState().setOpen(false)}>查看账单</Link>}
                </div>
              )}
              {changed && <p className="text-xs text-muted-foreground">账单已在别处修改，请在交易页处理。</p>}
              {name && rules && suggest && canAct && editing == null && (
                <button className="block py-1 text-left text-xs text-primary underline underline-offset-4"
                  disabled={busy} onClick={() => act({ action: 'edit', index: i, entry: { ...item.entry, ...choice } })}>
                  改为上两次的分类 · {[usual.name, usualSub?.name].filter(Boolean).join(' / ')}
                </button>
              )}
              {name && rules && !pending && mine && txn && editing == null && !suggest && (
                <div className="border-t border-dashed pt-2 text-xs text-muted-foreground">
                  {learned
                    ? '已记住「' + name + '」的分类'
                    : <button className="text-left text-primary" disabled={busy}
                        onClick={() => remember(name, row.category_id, row.subcategory_id)}>
                        {item.suggested && !rule && '下次也这样记？'}{rule ? '更新分类规则' : '记住分类'} · {name} → {path}
                      </button>}
                </div>
              )}
            </div>
          );
        })}
      </div>
      {multiple && <p className="border-t border-dashed px-3 py-2 text-right text-xs font-medium tabular-nums">{totals(items, live)}</p>}
      {pending && mine && <div className="flex gap-2 p-3 pt-1">
        <Button size="sm" variant="outline" disabled={busy} onClick={() => act({ action: 'cancel' })}>取消</Button>
        <Button size="sm" className="flex-1" disabled={busy || needsReview || editing != null} onClick={() => act({ action: 'confirm', allow_duplicates: allow })}>
          <Check className="size-4" />{multiple ? '全部确认' : '确认新增'}
        </Button>
      </div>}
      {pending && !mine && <p className="p-3 text-xs text-muted-foreground">等待发起人确认</p>}
      {!pending && mine && multiple && canUndoAll && <button disabled={busy} onClick={() => act({ action: 'undo' })} className="w-full border-t p-2 text-xs">整批撤销</button>}
      {error && <p className="p-3 text-xs text-destructive" role="alert">{error}</p>}
    </section>
  );
}
