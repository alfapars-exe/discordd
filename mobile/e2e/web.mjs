/** The web client in Chrome, as the other side of a conversation with the phone. */
import { createRequire } from 'node:module';

const { chromium } = createRequire(new URL('../../e2e/package.json', import.meta.url))(
  '@playwright/test',
);

export async function openWeb({ username, password, server, channel }) {
  // Its camera is a green picture with a moving shape, its microphone beeps.
  const browser = await chromium.launch({
    channel: 'chrome',
    args: ['--use-fake-ui-for-media-stream', '--use-fake-device-for-media-stream'],
  });
  const page = await browser.newPage();
  page.setDefaultTimeout(60_000);
  await page.addInitScript(() => localStorage.setItem('language', 'en'));
  await page.goto('http://localhost:3030/login', { timeout: 180_000 });
  await page.getByLabel(/^Username/i).fill(username);
  await page.getByLabel(/^Password/i).fill(password);
  await page.getByRole('button', { name: /^Log In$/ }).click();
  await page.getByRole('button', { name: 'User Profile', exact: true }).waitFor();
  // Greets a new account once; the second one only comes after the first.
  for (const [overlay, button] of [
    ['.welcome-overlay', '.welcome-btn'],
    ['.download-prompt-overlay', '.download-prompt-btn-dismiss'],
  ]) {
    const shown = page.locator(overlay);
    const appears = shown.waitFor({ timeout: 5000 }).then(
      () => true,
      () => false,
    );
    if (await appears) {
      await page.locator(button).click();
      await shown.waitFor({ state: 'hidden' });
    }
  }
  await page
    .getByRole('navigation', { name: 'Servers', exact: true })
    .getByTitle(server, { exact: true }) // Its label also counts unread messages.
    .click();
  await page.locator('button.ch-tree-item', { hasText: channel }).first().click();
  const composer = page.getByPlaceholder(/^Message #/i);
  await composer.waitFor();
  // Offered some time after encryption starts, and it covers everything.
  await page.addLocatorHandler(
    page.getByRole('heading', { name: 'Protect Your Encrypted Messages' }),
    () => page.getByRole('button', { name: 'Later', exact: true }).click(),
  );
  return {
    async send(text) {
      await composer.fill(text);
      await composer.press('Enter');
      await this.sees(text);
    },
    async sendPicture(path) {
      await page.locator('input[type=file]').first().setInputFiles(path);
      await composer.press('Enter');
    },
    /** Opens the newest hidden picture and waits until it is really drawn. */
    async seesPicture() {
      await page.getByRole('button', { name: "Show this message's attachments" }).last().click();
      await page.waitForFunction(() => {
        const pictures = [...document.querySelectorAll('.messages-scroll img[src^="blob:"]')];
        return pictures.some((picture) => picture.naturalWidth === 90);
      });
    },
    /** A message that follows one of the same person has the time behind its text. */
    sees: (text) => {
      const words = text.replace(/[.*+?^${}()|[\]\\]/g, '\\$&');
      const message = new RegExp(`^\\s*${words}\\s*(\\d{1,2}:\\d{2}.*)?$`, 'u');
      return page.locator('.messages-scroll').getByText(message).waitFor();
    },
    async joinVoice(name) {
      await page.getByTitle(`${name} — Join Voice`, { exact: true }).click();
      const join = page.getByRole('button', { name: 'Join Voice', exact: true });
      const joined = page.getByRole('button', { name: 'Turn camera on' }).first();
      await join.or(joined).first().waitFor();
      if (await join.isVisible()) await join.click();
      await joined.waitFor();
    },
    camera: (on) =>
      page
        .getByRole('button', { name: `Turn camera ${on ? 'on' : 'off'}` })
        .first()
        .click(),
    /** Waits until a video is drawn that has more in it than one colour. */
    seesVideo: () =>
      page.waitForFunction(
        () =>
          [...document.querySelectorAll('video')].some((video) => {
            if (!video.videoWidth) return false;
            const canvas = new OffscreenCanvas(32, 32).getContext('2d');
            canvas.drawImage(video, 0, 0, 32, 32);
            const { data } = canvas.getImageData(0, 0, 32, 32);
            const light = [];
            for (let at = 0; at < data.length; at += 4)
              light.push(data[at] + data[at + 1] + data[at + 2]);
            return Math.max(...light) - Math.min(...light) > 60;
          }),
        undefined,
        { polling: 500 },
      ),
    screenshot: (path) => page.screenshot({ path }),
    close: () => browser.close(),
  };
}
