import axios from 'axios';
import { logger } from '@/utils/logger';

import { AUTH_TOKEN_KEY, useAuthStore } from '@/stores/authStore';

export function sessionHeaders(): Record<string, string> {
  const { token, user } = useAuthStore.getState();
  return {
    ...(token && { Authorization: `Bearer ${token}` }),
    ...(user?.default_family_id && { 'X-Family-Id': user.default_family_id }),
  };
}

export function checkFamilyConflict(status: number, code?: string, authorization?: string) {
  if (status === 409 && code === 'FAMILY_CHANGED' && authorization === sessionHeaders().Authorization) {
    useAuthStore.setState({ familyChanged: true });
  }
}

const baseURL = import.meta.env.VITE_API_URL ?? '/api';

export const api = axios.create({
  baseURL,
  headers: {
    'Content-Type': 'application/json',
  },
});

api.interceptors.request.use((config) => {
  config.headers.set(sessionHeaders());

  const method = (config.method ?? 'get').toUpperCase();
  const url = `${config.baseURL ?? ''}${config.url ?? ''}`;
  logger.debug('API', `→ ${method} ${url}`, config.params ?? '');

  (config as unknown as Record<string, unknown>)._startTime = Date.now();

  return config;
}, undefined, { synchronous: true });

api.interceptors.response.use(
  (response) => {
    const start = (response.config as unknown as Record<string, unknown>)._startTime as number | undefined;
    const duration = start ? Date.now() - start : 0;
    const method = (response.config.method ?? 'get').toUpperCase();
    const url = `${response.config.baseURL ?? ''}${response.config.url ?? ''}`;

    logger.info('API', `← ${response.status} ${method} ${url} (${duration}ms)`);

    return response;
  },
  (error) => {
    const config = error.config;
    const start = config?._startTime as number | undefined;
    const duration = start ? Date.now() - start : 0;
    const method = (config?.method ?? 'get').toUpperCase();
    const url = config ? `${config.baseURL ?? ''}${config.url ?? ''}` : 'unknown';
    const status = error.response?.status ?? 'NETWORK';
    const message = error.response?.data?.error ?? error.message;

    logger.error('API', `← ${status} ${method} ${url} (${duration}ms): ${message}`);

    const current = config?.headers?.Authorization === sessionHeaders().Authorization;
    checkFamilyConflict(status, error.response?.data?.code, config?.headers?.Authorization);
    if (current && status === 401 && config?.headers?.Authorization) {
      if (localStorage.getItem(AUTH_TOKEN_KEY) === useAuthStore.getState().token) {
        localStorage.removeItem(AUTH_TOKEN_KEY);
      }
      if (typeof window !== 'undefined' && !window.location.pathname.endsWith('/login')) {
        window.location.assign('/login');
      }
    }
    return Promise.reject(error);
  },
);
