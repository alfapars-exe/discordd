const two = (value: number) => String(value).padStart(2, '0');

/** A moment as the two fields of the form show it, in the phone's own time zone. */
export function toFields(iso: string | null | undefined): { date: string; time: string } {
  if (!iso) return { date: '', time: '' };
  const at = new Date(iso);
  return {
    date: `${at.getFullYear()}-${two(at.getMonth() + 1)}-${two(at.getDate())}`,
    time: `${two(at.getHours())}:${two(at.getMinutes())}`,
  };
}

/** The moment that was typed, or null where there is no such date or time. */
export function fromFields(date: string, time: string): string | null {
  const day = /^(\d{4})-(\d{1,2})-(\d{1,2})$/.exec(date.trim());
  const clock = /^(\d{1,2}):(\d{2})$/.exec(time.trim());
  if (!day || !clock) return null;
  const [year, month, date_] = day.slice(1).map(Number) as [number, number, number];
  const [hours, minutes] = clock.slice(1).map(Number) as [number, number];
  const at = new Date(year, month - 1, date_, hours, minutes);
  // JavaScript turns 31 February into March and 25:00 into the next day.
  const real = at.getMonth() === month - 1 && at.getDate() === date_ && hours < 24 && minutes < 60;
  return real ? at.toISOString() : null;
}
