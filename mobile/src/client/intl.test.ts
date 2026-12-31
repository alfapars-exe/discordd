import { RelativeTimeFormat } from './intl';

test.each(['tr', 'en'])('says relative times as a browser does (%s)', (language) => {
  const ours = new RelativeTimeFormat(language);
  const browser = new Intl.RelativeTimeFormat(language, { numeric: 'auto' });
  for (const unit of ['second', 'minute', 'hour', 'day'] as const) {
    for (const value of [-28, -2, -1, 1, 2, 28]) {
      expect(ours.format(value, unit)).toBe(browser.format(value, unit));
    }
  }
  expect(ours.format(0, 'second')).toBe(browser.format(0, 'second'));
});
