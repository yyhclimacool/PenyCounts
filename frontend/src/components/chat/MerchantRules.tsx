import { useState } from 'react';
import { Button } from '@/components/ui/button';
import { Card, CardContent, CardDescription, CardHeader, CardTitle } from '@/components/ui/card';
import { useRequest } from '@/hooks/useRequest';
import { useToast } from '@/hooks/useToast';
import { useDataStore } from '@/stores/dataStore';
import * as bookings from '@/services/bookings';
import { getAll } from '@/services/categories';
import { CategoryFields } from './CategoryFields';

export function MerchantRules() {
  const rules = useRequest(bookings.listRules, useDataStore((s) => s.rulesRev));
  const categories = useRequest(getAll, useDataStore((s) => s.categoriesRev));
  const [editing, setEditing] = useState<bookings.MerchantRule | null>(null);
  const [busy, setBusy] = useState(false);

  async function apply(rule: bookings.MerchantRule, remove: boolean) {
    if (remove && !window.confirm('删除「' + rule.merchant + '」的分类规则？已记账单会保留。')) return;
    setBusy(true);
    try {
      if (remove) await bookings.forget(rule.id);
      else await bookings.remember(rule.merchant, rule.category_id, rule.subcategory_id);
      useDataStore.getState().invalidateRules();
      setEditing(null);
    } catch {
      useToast.getState().toast({ title: '规则更新失败，请重试', variant: 'destructive' });
    } finally {
      setBusy(false);
    }
  }

  return (
    <Card>
      <CardHeader>
        <CardTitle>商家分类规则</CardTitle>
        <CardDescription>在 AI 记账卡片上点「记住分类」即可添加。规则由当前家庭共享，明确指定分类时优先按你的要求记账。</CardDescription>
      </CardHeader>
      <CardContent className="divide-y text-sm">
        {rules.failed || categories.failed ? <p role="alert">加载规则失败</p>
          : rules.loading || categories.loading ? <p>加载中…</p>
          : !rules.data?.length && <p className="text-muted-foreground">还没有保存规则</p>}
        {rules.data?.map((rule) => {
          const category = categories.data?.find((c) => c.id === rule.category_id);
          const sub = category?.subcategories?.find((s) => s.id === rule.subcategory_id);
          return (
            <div key={rule.id} className="flex flex-wrap items-center gap-2 py-2">
              <div className="min-w-32 flex-1">
                <strong className="break-all">{rule.merchant}</strong>
                <div className="text-xs text-muted-foreground">{rule.type === 'expense' ? '支出' : '收入'} · {[category?.name, sub?.name].filter(Boolean).join(' / ')}</div>
              </div>
              {editing?.id === rule.id ? (
                <>
                  <CategoryFields categories={categories.data?.filter((c) => c.type === rule.type) ?? []}
                    category={editing.category_id} subcategory={editing.subcategory_id}
                    onChange={(category_id, subcategory_id) => setEditing({ ...editing, category_id, subcategory_id })} />
                  <Button size="sm" disabled={busy} onClick={() => apply(editing, false)}>保存</Button>
                  <Button size="sm" variant="ghost" disabled={busy} onClick={() => setEditing(null)}>取消</Button>
                </>
              ) : (
                <>
                  <Button size="sm" variant="outline" disabled={busy} onClick={() => setEditing(rule)}>修改</Button>
                  <Button size="sm" variant="ghost" disabled={busy} onClick={() => apply(rule, true)}>删除</Button>
                </>
              )}
            </div>
          );
        })}
      </CardContent>
    </Card>
  );
}
