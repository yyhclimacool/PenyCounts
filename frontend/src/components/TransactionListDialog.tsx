import { useRequest } from '@/hooks/useRequest';
import { Button } from '@/components/ui/button';
import { useCallback, useState, useMemo } from 'react';
import { Loader2, ReceiptText, MapPin } from 'lucide-react';

import {
  Dialog,
  DialogContent,
  DialogHeader,
  DialogTitle,
  DialogDescription,
} from '@/components/ui/dialog';
import * as transactionsService from '@/services/transactions';
import * as categoriesService from '@/services/categories';
import { formatCurrency, formatDate } from '@/utils/format';
import { cn } from '@/utils/cn';

interface TransactionListDialogProps {
  open: boolean;
  onOpenChange: (open: boolean) => void;
  title: string;
  startDate?: string;
  endDate?: string;
  currency: string;
  categoryId?: string;
  type?: 'income' | 'expense';
  memberName?: string;
  socialOnly?: boolean;
}

export function TransactionListDialog({
  open,
  onOpenChange,
  title,
  startDate,
  endDate,
  categoryId,
  currency,
  type,
  memberName,
  socialOnly,
}: TransactionListDialogProps) {
  const [page, setPage] = useState(1);
  const load = useCallback((signal: AbortSignal) => transactionsService.list({
    start_date: startDate,
    end_date: endDate,
    category_id: categoryId,
    type,
    member_name: memberName,
    social_only: socialOnly,
    currency,
    page,
    per_page: 100,
  }, signal), [startDate, endDate, categoryId, type, memberName, socialOnly, currency, page]);
  const rows = useRequest(load);
  const cats = useRequest(categoriesService.getAll);
  const loading = rows.loading || cats.loading;
  const total = rows.data?.total ?? 0;
  const pages = Math.ceil(total / 100);

  const enrichedTransactions = useMemo(() => {
    const categories = cats.data ?? [];
    const catMap = new Map(categories.map((c) => [c.id, c]));
    const subMap = new Map(
      categories.flatMap((c) => (c.subcategories ?? []).map((s) => [s.id, s])),
    );
    return (rows.data?.data ?? []).map((tx) => ({
      ...tx,
      category: catMap.get(tx.category_id),
      subcategory: tx.subcategory_id ? subMap.get(tx.subcategory_id) : undefined,
      share: tx.members?.find((m) => m.member_name === memberName)?.share_amount,
    }));
  }, [rows.data, cats.data, memberName]);

  return (
    <Dialog open={open} onOpenChange={onOpenChange}>
      <DialogContent className="max-h-[80vh] flex flex-col">
        <DialogHeader>
          <DialogTitle>{title}</DialogTitle>
          {!loading && (
            <DialogDescription>
              {rows.failed || cats.failed ? '加载失败，请重试' : '共 ' + total + ' 笔交易'}
            </DialogDescription>
          )}
        </DialogHeader>

        <div className="flex-1 overflow-y-auto -mx-6 px-6">
          {loading ? (
            <div className="flex items-center justify-center py-12">
              <Loader2 className="size-6 animate-spin text-primary" />
            </div>
          ) : rows.failed || cats.failed ? null : enrichedTransactions.length === 0 ? (
            <div className="flex flex-col items-center py-12 text-muted-foreground">
              <ReceiptText className="size-10 mb-2 opacity-40" />
              <p className="text-sm">暂无交易记录</p>
            </div>
          ) : (
            <div className="flex flex-col gap-0.5">
              {enrichedTransactions.map((tx) => (
                <div
                  key={tx.id}
                  className="flex items-center gap-3 py-2.5 px-2 rounded-lg hover:bg-muted/50 transition-colors"
                >
                  <span className="text-lg size-8 flex items-center justify-center rounded-lg bg-muted/60 shrink-0">
                    {tx.category?.icon ?? '📝'}
                  </span>
                  <div className="flex-1 min-w-0">
                    <p className="text-sm font-medium truncate">
                      {tx.category?.name ?? '未分类'}
                      {tx.subcategory && (
                        <span className="text-muted-foreground font-normal">
                          {' '}/ {tx.subcategory.name}
                        </span>
                      )}
                    </p>
                    <div className="flex items-center gap-2 text-xs text-muted-foreground mt-0.5">
                      <span>{formatDate(tx.date)}</span>
                      {tx.location && (
                        <span className="inline-flex items-center gap-0.5">
                          <MapPin className="size-3" />
                          {tx.location}
                        </span>
                      )}
                      {tx.note && (
                        <span className="truncate max-w-[120px]">{tx.note}</span>
                      )}
                    </div>
                  </div>
                  <span
                    className={cn(
                      'text-sm font-semibold tabular-nums whitespace-nowrap',
                      tx.type === 'income' ? 'text-income' : 'text-expense',
                    )}
                  >
                    {tx.type === 'income' ? '+' : '-'}
                    {formatCurrency(tx.share ?? tx.amount, tx.currency)}
                    {tx.share != null && (tx.members?.length ?? 0) > 1 && (
                      <span className="block text-xs text-muted-foreground">
                        整笔 {formatCurrency(tx.amount, tx.currency)}
                      </span>
                    )}
                  </span>
                </div>
              ))}
            </div>
          )}
        </div>
        {pages > 1 && (
          <div className="flex items-center justify-center gap-3">
            <Button size="sm" variant="outline" disabled={page <= 1} onClick={() => setPage(page - 1)}>上一页</Button>
            <span>{page} / {pages}</span>
            <Button size="sm" variant="outline" disabled={page >= pages} onClick={() => setPage(page + 1)}>下一页</Button>
          </div>
        )}
      </DialogContent>
    </Dialog>
  );
}
