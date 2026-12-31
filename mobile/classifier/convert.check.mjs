/**
 * Compares what convert.mjs makes with the web: `node --test classifier/convert.check.mjs`.
 * The expected sexual shares were calculated with the web's TensorFlow.js.
 */
import assert from 'node:assert/strict';
import { readFileSync } from 'node:fs';
import { test } from 'node:test';
import { prepareDisturbingPixels } from '../../client/src/media/disturbingPreprocessing.ts';
import { convert } from './convert.mjs';

const runtime = new URL('../../client/public/media-classifier/v2/', import.meta.url);
const { env, InferenceSession, Tensor } = await import(new URL('ort.wasm.min.mjs', runtime));
env.wasm.numThreads = 1;
env.wasm.wasmBinary = readFileSync(new URL('ort-wasm-simd-threaded.wasm', runtime));
env.wasm.wasmPaths = { mjs: new URL('ort-wasm-simd-threaded.mjs', runtime).href };
const model = await InferenceSession.create(convert(), { executionProviders: ['wasm'] });

/** Drawn from a formula, so the same everywhere. */
function picture(width, height, [a, b, c], alpha = 255) {
  const pixels = new Uint8Array(width * height * 4);
  for (let y = 0, at = 0; y < height; y++) {
    for (let x = 0; x < width; x++, at += 4) {
      const far = (((x * 2 - width) ** 2 + (y * 2 - height) ** 2) * 100) / (width * height);
      pixels.set(far < a ? [b, c, 90] : [(x * c) >> 6, (y * b) >> 6, (x + y) & 255], at);
      pixels[at + 3] = alpha;
    }
  }
  return pixels;
}

for (const [width, height, colours, expected] of [
  [180, 400, [20, 140, 160], 0.37269],
  [180, 400, [60, 230, 90], 0.1304],
  [1600, 1200, [120, 200, 130], 0.00011],
  [100, 80, [60, 140, 190], 0.00035],
  [224, 224, [200, 250, 90], 0.01214],
]) {
  test(`a picture of ${width} by ${height} counts as on the web`, async () => {
    const pixels = picture(width, height, colours);
    const { sexual, image } = await model.run({
      pixels: new Tensor('uint8', pixels, [height, width, 4]),
    });
    assert.ok(Math.abs(sexual.data[0] - expected) < 0.0001, `${sexual.data[0]}`);

    const rgb = pixels.filter((_, at) => at % 4 !== 3);
    const web = prepareDisturbingPixels(rgb, width, height);
    // Pillow rounds after each direction, so one step of 255 may be off.
    assert.ok(web.every((value, at) => Math.abs(value - image.data[at]) <= 1));
  });
}

test('transparency is not looked at, as on the web', async () => {
  const [clear, solid] = await Promise.all(
    [0, 255].map(async (alpha) => {
      const pixels = new Tensor('uint8', picture(64, 64, [20, 140, 160], alpha), [64, 64, 4]);
      return (await model.run({ pixels })).sexual.data[0];
    }),
  );
  assert.equal(clear, solid);
});
