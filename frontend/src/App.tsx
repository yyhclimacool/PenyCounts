import { lazy, Suspense, useEffect, useState } from 'react';
import { Routes, Route, Navigate } from 'react-router';

import { AUTH_TOKEN_KEY, useAuthStore } from '@/stores/authStore';
import { getMe } from '@/services/auth';
import { AppLayout } from '@/components/layout/AppLayout';
import { Toaster } from '@/components/ui/toast';

const LoginPage = lazy(() => import('@/pages/LoginPage'));
const RegisterPage = lazy(() => import('@/pages/RegisterPage'));
const TransactionsPage = lazy(() => import('@/pages/TransactionsPage'));
// const SocialGiftsPage = lazy(() => import('@/pages/SocialGiftsPage'));
const CategoriesPage = lazy(() => import('@/pages/CategoriesPage'));
const StatisticsPage = lazy(() => import('@/pages/StatisticsPage'));
const BudgetsPage = lazy(() => import('@/pages/BudgetsPage'));
const ReportPage = lazy(() => import('@/pages/ReportPage'));
const SettingsPage = lazy(() => import('@/pages/SettingsPage'));

function RequireAuth({ children }: { children: React.ReactNode }) {
  const isAuthenticated = useAuthStore((s) => s.isAuthenticated);
  const user = useAuthStore((s) => s.user);
  if (!isAuthenticated) {
    return <Navigate to="/login" replace />;
  }
  if (!user) return <PageLoader />;
  return children;
}

function RedirectIfAuth({ children }: { children: React.ReactNode }) {
  const isAuthenticated = useAuthStore((s) => s.isAuthenticated);
  if (isAuthenticated) {
    return <Navigate to="/" replace />;
  }
  return children;
}

function PageLoader() {
  return (
    <div className="flex items-center justify-center py-20">
      <div className="h-8 w-8 animate-spin rounded-full border-4 border-primary border-t-transparent" />
    </div>
  );
}

export default function App() {
  const token = useAuthStore((s) => s.token);
  const user = useAuthStore((s) => s.user);
  const setUser = useAuthStore((s) => s.setUser);

  const [failedToken, setFailedToken] = useState<string | null>(null);
  const familyChanged = useAuthStore((s) => s.familyChanged);
  useEffect(() => {
    if (!token || user) return;
    let active = true;
    getMe().then((profile) => {
      if (active) setUser(profile);
    }).catch(() => {
      if (active) setFailedToken(token);
    });
    return () => { active = false; };
  }, [token, user, setUser]);

  useEffect(() => {
    const syncLogin = (event: StorageEvent) => {
      if (event.key === AUTH_TOKEN_KEY && event.newValue !== token) window.location.reload();
    };
    window.addEventListener('storage', syncLogin);
    return () => window.removeEventListener('storage', syncLogin);
  }, [token]);

  if (token && !user && failedToken === token) {
    return <button onClick={() => window.location.reload()}>加载账户失败，点击重试</button>;
  }

  return (
    <>
      {familyChanged && (
        <div role="alert" className="fixed inset-x-0 top-0 z-[100] bg-destructive p-3 text-center text-white">
          当前家庭已在其他页面切换。请先复制未保存的内容，再
          <button className="underline" onClick={() => window.location.reload()}>刷新页面</button>
        </div>
      )}
      <Suspense fallback={<PageLoader />}>
        <Routes>
          <Route
            path="/login"
            element={
              <RedirectIfAuth>
                <LoginPage />
              </RedirectIfAuth>
            }
          />
          <Route
            path="/register"
            element={
              <RedirectIfAuth>
                <RegisterPage />
              </RedirectIfAuth>
            }
          />

          <Route
            element={
              <RequireAuth>
                <AppLayout key={[user?.id, user?.default_family_id].join("/")} />
              </RequireAuth>
            }
          >
            <Route index element={<StatisticsPage />} />
            <Route path="transactions" element={<TransactionsPage />} />
            <Route path="categories" element={<CategoriesPage />} />
            <Route path="budgets" element={<BudgetsPage />} />
            <Route path="report" element={<ReportPage />} />
            <Route path="statistics" element={<Navigate to="/" replace />} />
            <Route path="settings" element={<SettingsPage />} />
          </Route>

          <Route path="*" element={<Navigate to="/" replace />} />
        </Routes>
      </Suspense>

      <Toaster />
    </>
  );
}
