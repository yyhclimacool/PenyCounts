import type { Category } from '@/types';

export function CategoryFields({ categories, category, subcategory, onChange }: {
  categories: Category[];
  category: string;
  subcategory?: string | null;
  onChange: (category: string, subcategory: string | null) => void;
}) {
  const subs = categories.find((c) => c.id === category)?.subcategories ?? [];
  const input = 'w-full min-w-0 rounded-md border bg-background px-1.5 py-2 text-sm';
  return (
    <div className="grid grid-cols-2 gap-2">
      <select className={input} value={category} aria-label="分类" onChange={(e) => onChange(e.target.value, null)}>
        <option value="" disabled>选择分类</option>
        {categories.map((c) => <option key={c.id} value={c.id}>{c.icon} {c.name}{c.user_id ? ' · 自定义' : ''}</option>)}
      </select>
      <select className={input} value={subcategory ?? ''} aria-label="子分类" onChange={(e) => onChange(category, e.target.value || null)}>
        <option value="">不分子类</option>
        {subs.map((sub) => <option key={sub.id} value={sub.id}>{sub.name}{sub.user_id ? ' · 自定义' : ''}</option>)}
      </select>
    </div>
  );
}
