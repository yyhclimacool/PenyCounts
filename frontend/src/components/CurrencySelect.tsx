import { Select, SelectContent, SelectItem, SelectTrigger, SelectValue } from '@/components/ui/select';

export function CurrencySelect({ value, onChange }: {
  value: string;
  onChange: (currency: string) => void;
}) {
  return (
    <Select value={value} onValueChange={onChange}>
      <SelectTrigger className="w-24" aria-label="统计币种">
        <SelectValue />
      </SelectTrigger>
      <SelectContent>
        {['CNY', 'USD', 'EUR', 'JPY', 'GBP'].map((code) => (
          <SelectItem key={code} value={code}>{code}</SelectItem>
        ))}
      </SelectContent>
    </Select>
  );
}
