const fold = (text: string) =>
  text
    .toLowerCase()
    .replace(/i\u0307/g, 'i')
    .replace(/ı/g, 'i');

/** Whether a search finds this text. Capitals and the Turkish i and ı make no difference, whatever the phone's language. */
export const contains = (text: string | null | undefined, part: string) =>
  fold(text ?? '').includes(fold(part.trim()));
