/**
 * For tests: `server.answers[x] = () => fails(401, 'MFA_REQUIRED')` answers as
 * the server does, with the code beside the message.
 */
export const fails = (status: number, code: string, error = code): [number, unknown] => [
  status,
  { code, error },
];

/** To be called in beforeAll, after test/app.tsx has put its fetch in place. */
export function answerWithCodes() {
  const plain = globalThis.fetch;
  globalThis.fetch = (async (...request: Parameters<typeof fetch>) => {
    const response = await plain(...request);
    if (response.ok) return response;
    const { error } = await response.json();
    return new Response(
      JSON.stringify({ success: false, ...(typeof error === 'object' ? error : { error }) }),
      { status: response.status, headers: { 'Content-Type': 'application/json' } },
    );
  }) as typeof fetch;
}
