type UnauthorizedHandler = (baseUrl: string, token: string) => void;
const unauthorizedHandlers = new Set<UnauthorizedHandler>();

export function notifyUnauthorized(baseUrl: string, token: string): void {
  for (const handler of unauthorizedHandlers) handler(baseUrl, token);
}

export function onUnauthorized(handler: UnauthorizedHandler): () => void {
  unauthorizedHandlers.add(handler);
  return () => {
    unauthorizedHandlers.delete(handler);
  };
}

/** Only requests carrying an existing session token can expire that session.
 * Password failures and permission failures (403) must not sign it out. */
export async function authenticatedFetch(
  baseUrl: string,
  token: string,
  url: string,
  options: RequestInit = {},
): Promise<Response> {
  const headers = new Headers(options.headers);
  headers.set("Authorization", `Bearer ${token}`);
  const response = await fetch(url, { ...options, headers });
  if (response.status === 401) notifyUnauthorized(baseUrl, token);
  return response;
}
