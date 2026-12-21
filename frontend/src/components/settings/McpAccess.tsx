import { useEffect, useState } from 'react';
import { Check, Copy, Plug, Plus } from 'lucide-react';
import { Button } from '@/components/ui/button';
import { Card, CardContent, CardDescription, CardHeader, CardTitle } from '@/components/ui/card';
import {
  Dialog, DialogContent, DialogDescription, DialogFooter, DialogHeader, DialogTitle,
} from '@/components/ui/dialog';
import { Input } from '@/components/ui/input';
import { Label } from '@/components/ui/label';
import { Tabs, TabsContent, TabsList, TabsTrigger } from '@/components/ui/tabs';
import { useToast } from '@/hooks/useToast';
import * as mcp from '@/services/mcp';
import type { McpTokenInfo } from '@/types';

const clients = [
  { name: 'Cursor', file: '~/.cursor/mcp.json' },
  { name: 'Codex', file: '~/.codex/config.toml' },
  { name: 'Claude Code', file: '.mcp.json' },
];

function configFor(name: string, url: string) {
  if (name === 'Codex') {
    return `[mcp_servers.penycounts]\nurl = "${url}"\nbearer_token_env_var = "PENYCOUNTS_MCP_TOKEN"`;
  }
  const server = {
    ...(name === 'Claude Code' && { type: 'http' }),
    url,
    headers: {
      Authorization: name === 'Cursor'
        ? 'Bearer ${env:PENYCOUNTS_MCP_TOKEN}'
        : 'Bearer ${PENYCOUNTS_MCP_TOKEN}',
    },
  };
  return JSON.stringify({ mcpServers: { penycounts: server } }, null, 2);
}

function CopyButton({ label, value }: { label: string; value: string }) {
  const toast = useToast((s) => s.addToast);
  const [copied, setCopied] = useState(false);
  useEffect(() => {
    if (!copied) return;
    const timer = window.setTimeout(() => setCopied(false), 1800);
    return () => window.clearTimeout(timer);
  }, [copied]);

  async function copy() {
    try {
      await navigator.clipboard.writeText(value);
      setCopied(true);
    } catch {
      toast({ title: '无法访问剪贴板，请选中文本手动复制', variant: 'destructive' });
    }
  }
  return (
    <Button type="button" variant="ghost" size="sm" onClick={copy} aria-label={`复制${label}`} className="shrink-0 max-sm:px-2">
      {copied ? <Check className="text-income" /> : <Copy />}
      <span aria-live="polite" className="min-w-9 group-[[data-compact]]:max-sm:sr-only">{copied ? '已复制' : '复制'}</span>
    </Button>
  );
}

function ClientSetup() {
  const url = mcp.endpoint();
  return (
    <>
      <div data-compact className="group flex items-center gap-2 rounded-lg bg-muted/60 py-1 pl-3 pr-1">
        <code className="min-w-0 flex-1 select-all text-xs [overflow-wrap:anywhere] max-sm:tracking-tight sm:text-sm">{url}</code>
        <CopyButton label="服务地址" value={url} />
      </div>
      <details className="text-sm">
        <summary className="cursor-pointer font-medium text-primary hover:underline">客户端配置示例</summary>
        <p className="my-3 text-muted-foreground">
          将令牌保存到客户端的环境变量 <code className="inline-block max-w-full break-all">PENYCOUNTS_MCP_TOKEN</code>，
          把对应配置合并到下方文件后重启客户端。远程连接请使用 HTTPS。
        </p>
        <Tabs defaultValue="Cursor">
          <TabsList className="w-full sm:w-auto" aria-label="MCP 客户端">
            {clients.map(({ name }) => (
              <TabsTrigger key={name} value={name} className="flex-1 px-2 sm:px-3">{name}</TabsTrigger>
            ))}
          </TabsList>
          {clients.map(({ name, file }) => {
            const config = configFor(name, url);
            return (
              <TabsContent key={name} value={name} className="mt-2 rounded-lg bg-muted/60 p-3">
                <div data-compact className="group flex items-center justify-between gap-2">
                  <code className="break-all text-xs sm:text-sm">{file}</code>
                  <CopyButton label="配置" value={config} />
                </div>
                <pre className="mt-2 overflow-x-auto select-all pb-1 text-xs leading-5">{config}</pre>
              </TabsContent>
            );
          })}
        </Tabs>
      </details>
    </>
  );
}

type Action = { kind: 'create' } | { kind: 'issued'; token: string } | { kind: 'revoke'; info: McpTokenInfo };

export function McpAccess({ familyName }: { familyName: string }) {
  const toast = useToast((s) => s.addToast);
  const [tokens, setTokens] = useState<McpTokenInfo[] | 'error' | null>(null);
  const [retry, setRetry] = useState(0);
  const [action, setAction] = useState<Action | null>(null);
  const [pending, setPending] = useState(false);

  useEffect(() => {
    const controller = new AbortController();
    mcp.listTokens(controller.signal).then(setTokens).catch(() => {
      if (!controller.signal.aborted) setTokens('error');
    });
    return () => controller.abort();
  }, [retry]);

  async function submit(form: React.FormEvent<HTMLFormElement>) {
    form.preventDefault();
    if (pending || !Array.isArray(tokens)) return;
    const data = new FormData(form.currentTarget);
    setPending(true);
    try {
      if (action?.kind === 'create') {
        const scope = data.get('scope');
        const { token, info } = await mcp.issueToken(
          String(data.get('name')).trim(),
          scope === 'manage' || scope === 'create' ? scope : 'read',
        );
        setTokens([info, ...tokens]);
        setAction({ kind: 'issued', token });
      } else if (action?.kind === 'revoke') {
        await mcp.revokeToken(action.info.id);
        setTokens(tokens.filter((t) => t.id !== action.info.id));
        setAction(null);
        toast({ title: '令牌已撤销', variant: 'success' });
      }
    } catch {
      toast({ title: '操作失败，请刷新后重试', variant: 'destructive' });
    } finally {
      setPending(false);
    }
  }

  return (
    <Card id="mcp" className="min-w-0">
      <CardHeader className="gap-3">
        <div className="flex items-center justify-between gap-2">
          <div className="flex items-center gap-3">
            <div className="rounded-xl bg-primary/10 p-2.5"><Plug className="size-5 text-primary" /></div>
            <CardTitle>MCP 接入</CardTitle>
          </div>
          <Button size="sm" disabled={!Array.isArray(tokens)} onClick={() => setAction({ kind: 'create' })}>
            <Plus /> 创建令牌
          </Button>
        </div>
        <CardDescription className="break-words">
          让 Cursor、Codex 或 Claude Code 访问「{familyName}」。令牌固定绑定此家庭，有效期 90 天。
        </CardDescription>
      </CardHeader>
      <CardContent className="space-y-4">
        <ClientSetup />
        <div className="border-t pt-3 text-sm">
          {tokens === null ? (
            <p role="status" className="text-muted-foreground">正在加载令牌…</p>
          ) : tokens === 'error' ? (
            <div role="alert">令牌加载失败
              <Button variant="link" onClick={() => { setTokens(null); setRetry((n) => n + 1); }}>重试</Button>
            </div>
          ) : tokens.length === 0 ? (
            <p className="text-muted-foreground">暂无有效令牌，建议为每个客户端单独创建。</p>
          ) : (
            <ul className="divide-y">
              {tokens.map((info) => (
                <li key={info.id} className="flex items-center justify-between gap-3 py-3 first:pt-0 last:pb-0">
                  <div className="min-w-0">
                    <p className="break-all font-medium">{info.name}</p>
                    <p className="mt-1 text-muted-foreground">
                      {info.can_manage ? '完整读写' : info.can_create ? '查账和新增' : '只读'} · {new Date(info.expires_at).toLocaleDateString('zh-CN')} 到期
                    </p>
                  </div>
                  <Button variant="ghost" size="sm" className="text-destructive"
                    onClick={() => setAction({ kind: 'revoke', info })}>撤销</Button>
                </li>
              ))}
            </ul>
          )}
        </div>
      </CardContent>
      <Dialog open={action !== null} onOpenChange={(open) => { if (!open && !pending) setAction(null); }}>
        <DialogContent className="max-h-[90dvh] w-[calc(100%-2rem)] overflow-y-auto">
          {action?.kind === 'issued' ? (
            <>
              <DialogHeader>
                <DialogTitle>令牌已创建</DialogTitle>
                <DialogDescription>仅显示这一次，请立即保存。不要发送给模型或提交到代码仓库。</DialogDescription>
              </DialogHeader>
              <code className="select-all break-all rounded-lg bg-muted/70 p-3 text-sm">{action.token}</code>
              <DialogFooter className="gap-2">
                <CopyButton label="令牌" value={action.token} />
                <Button onClick={() => setAction(null)}>已保存</Button>
              </DialogFooter>
            </>
          ) : (
            <form onSubmit={submit} className="space-y-5">
              {action?.kind === 'create' ? (
                <>
                  <DialogHeader>
                    <DialogTitle>创建 MCP 令牌</DialogTitle>
                    <DialogDescription className="break-words">仅访问「{familyName}」，请选择客户端需要的最低权限。</DialogDescription>
                  </DialogHeader>
                  <div className="space-y-2">
                    <Label htmlFor="mcp-name">令牌名称</Label>
                    <Input id="mcp-name" name="name" placeholder="例如：工作电脑上的 Cursor" required
                      pattern=".*\S.*" maxLength={60} autoComplete="off" disabled={pending} />
                  </div>
                  <fieldset className="space-y-2 text-sm" disabled={pending}>
                    <legend className="font-medium">访问权限</legend>
                    <label className="flex cursor-pointer items-center gap-2">
                      <input type="radio" name="scope" value="read" defaultChecked className="accent-primary" />
                      只读：账单、分类、人员、人情和统计
                    </label>
                    <label className="flex cursor-pointer items-center gap-2">
                      <input type="radio" name="scope" value="create" className="accent-primary" />
                      查账和新增：还可记录收支和人情
                    </label>
                    <label className="flex cursor-pointer items-start gap-2">
                      <input type="radio" name="scope" value="manage" className="mt-1 shrink-0 accent-primary" />
                      <span>
                        完整读写：还可修改、删除家庭账单和人情
                        <span className="mt-1 block text-muted-foreground">
                          包括其他成员的记录。删除前会返回预览，确认后关联记录也会删除，无法撤销。
                        </span>
                      </span>
                    </label>
                  </fieldset>
                </>
              ) : (
                <DialogHeader>
                  <DialogTitle>撤销令牌？</DialogTitle>
                  <DialogDescription className="break-all">
                    使用「{action?.info.name}」的客户端将立即失去访问权限。已记账单不受影响。
                  </DialogDescription>
                </DialogHeader>
              )}
              <DialogFooter className="gap-2">
                <Button type="button" variant="outline" disabled={pending} onClick={() => setAction(null)}>取消</Button>
                <Button type="submit" disabled={pending} variant={action?.kind === 'create' ? 'default' : 'destructive'}>
                  {pending ? '处理中…' : action?.kind === 'create' ? '创建令牌' : '确认撤销'}
                </Button>
              </DialogFooter>
            </form>
          )}
        </DialogContent>
      </Dialog>
    </Card>
  );
}
