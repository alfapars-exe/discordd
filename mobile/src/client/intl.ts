/** Relative times ("5 dakika önce"), which the phone's JavaScript engine lacks. */
type Words = {
  units: Record<string, string>;
  special: Record<string, string>;
  phrase: (count: number, unit: string, past: boolean) => string;
};

const languages: Record<string, Words> = {
  tr: {
    units: {
      second: 'saniye',
      minute: 'dakika',
      hour: 'saat',
      day: 'gün',
      week: 'hafta',
      month: 'ay',
      year: 'yıl',
    },
    special: {
      '0 second': 'şimdi',
      '0 day': 'bugün',
      '-1 day': 'dün',
      '1 day': 'yarın',
      '-2 day': 'evvelsi gün',
      '2 day': 'öbür gün',
    },
    phrase: (count, unit, past) => `${count} ${unit} ${past ? 'önce' : 'sonra'}`,
  },
  en: {
    units: {
      second: 'second',
      minute: 'minute',
      hour: 'hour',
      day: 'day',
      week: 'week',
      month: 'month',
      year: 'year',
    },
    special: { '0 second': 'now', '0 day': 'today', '-1 day': 'yesterday', '1 day': 'tomorrow' },
    phrase: (count, unit, past) => {
      const units = count === 1 ? unit : `${unit}s`;
      return past ? `${count} ${units} ago` : `in ${count} ${units}`;
    },
  },
};

/** Only what the client uses: whole numbers, `numeric: "auto"`, Turkish and English. */
export class RelativeTimeFormat {
  private readonly words: Words;
  constructor(locale: string) {
    this.words = languages[locale.slice(0, 2)] ?? languages.en;
  }
  format(value: number, unit: string): string {
    const special = this.words.special[`${value} ${unit}`];
    return special ?? this.words.phrase(Math.abs(value), this.words.units[unit], value < 0);
  }
}

if (!Intl.RelativeTimeFormat) Object.assign(Intl, { RelativeTimeFormat });
