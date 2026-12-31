/** The code of an emailed link; people paste the whole link or the code alone. */
export function linkToken(pasted: string): string {
  const token = /[?&#]token=([^&#\s]+)/.exec(pasted)?.[1];
  if (!token) return pasted.trim();
  try {
    return decodeURIComponent(token);
  } catch {
    return token;
  }
}
