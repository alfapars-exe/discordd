/**
 * Turns the web's sexual-content model (TensorFlow.js) into ONNX, which phones
 * can run, with the same weights. The graph also prepares the picture for both
 * models, so that Android and iOS only decode it.
 *   node convert.mjs <output file>
 *
 * In:  pixels, uint8 [height, width, 4], red green blue alpha
 * Out: sexual, float [1], the share of the classes the web adds up;
 *      image, float [1, 3, 224, 224], the input of media-classifier/v2/model.onnx
 */
import { readFileSync, writeFileSync } from 'node:fs';
import { join, resolve } from 'node:path';

const source = join(import.meta.dirname, '../../client/public/media-classifier/v1');

// Just enough of protobuf to write a model.
function varint(value) {
  const bytes = [];
  let rest = BigInt.asUintN(64, BigInt(value));
  do {
    const more = rest > 127n;
    bytes.push(Number(rest & 127n) | (more ? 128 : 0));
    rest >>= 7n;
  } while (rest);
  return Buffer.from(bytes);
}
const int = (field, value) => Buffer.concat([varint(field << 3), varint(value)]);
const bytes = (field, value) => {
  const content = Buffer.from(value);
  return Buffer.concat([varint((field << 3) | 2), varint(content.length), content]);
};
const message = (field, ...parts) => bytes(field, Buffer.concat(parts));
const float32 = (values) => Buffer.from(new Float32Array(values).buffer);

const FLOAT = 1;
const UINT8 = 2;
const INT64 = 7;

function attribute(name, value) {
  if (typeof value === 'string') return message(5, bytes(1, name), bytes(4, value), int(20, 3));
  if (Array.isArray(value)) {
    return message(5, bytes(1, name), ...value.map((one) => int(8, one)), int(20, 7));
  }
  if (Number.isInteger(value)) return message(5, bytes(1, name), int(3, value), int(20, 2));
  const number = Buffer.concat([varint((2 << 3) | 5), float32([value])]);
  return message(5, bytes(1, name), number, int(20, 1));
}

export function convert() {
  const { modelTopology, weightsManifest } = JSON.parse(
    readFileSync(join(source, 'model.json'), 'utf8'),
  );
  const packed = readFileSync(join(source, 'group1-shard1of1'));
  const graph = [];

  const node = (type, inputs, output, attributes = {}) => {
    graph.push(
      message(
        1,
        ...inputs.map((name) => bytes(1, name)),
        bytes(2, output),
        bytes(4, type),
        ...Object.entries(attributes).map(([name, value]) => attribute(name, value)),
      ),
    );
    return output;
  };
  const constant = (name, type, dims, raw) => {
    const sizes = dims.map((size) => int(1, size));
    graph.push(message(5, ...sizes, int(2, type), bytes(8, name), bytes(9, raw)));
    return name;
  };
  const floats = (name, values, dims = []) => constant(name, FLOAT, dims, float32(values));
  const ints = (name, values) =>
    constant(
      name,
      INT64,
      [values.length],
      Buffer.from(new BigInt64Array(values.map(BigInt)).buffer),
    );

  // Weights stay in one byte each, as they are stored; the phone unpacks them at the start.
  const weights = new Map();
  let at = 0;
  for (const { name, shape, quantization } of weightsManifest[0].weights) {
    const size = shape.reduce((product, length) => product * length, 1);
    if (quantization?.dtype !== 'uint8') throw new Error(`Unexpected weights: ${name}`);
    weights.set(name, { shape, quantization, values: packed.subarray(at, at + size) });
    at += size;
  }
  if (at !== packed.length) throw new Error('Weights are left over');
  /** `order` moves the axes from TensorFlow's order to ONNX's. */
  const weight = (name, order) => {
    const { shape, quantization, values } = weights.get(name);
    weights.delete(name);
    const stored = constant(`${name}/stored`, UINT8, shape, values);
    const number = node('Cast', [stored], `${name}/number`, { to: FLOAT });
    const scale = floats(`${name}/scale`, [quantization.scale]);
    const scaled = node('Mul', [number, scale], `${name}/scaled`);
    const value = node('Add', [scaled, floats(`${name}/min`, [quantization.min])], `${name}/value`);
    return order ? node('Transpose', [value], name, { perm: order }) : value;
  };

  // The picture, for the other model as Pillow resizes it, for this one as TensorFlow does.
  const colours = ['zero', 'three', 'last'].map((name, index) =>
    ints(name, [[0], [3], [2]][index]),
  );
  const rgb = node('Slice', ['pixels', ...colours], 'rgb');
  const planes = node('Transpose', [rgb], 'planes', { perm: [2, 0, 1] });
  const batch = node('Unsqueeze', [planes, 'zero'], 'batch');
  const target = ints('target', [1, 3, 224, 224]);
  const resize = (input, output, attributes) =>
    node('Resize', [input, '', '', target], output, { mode: 'linear', ...attributes });
  const small = resize(batch, 'small', {
    antialias: 1,
    exclude_outside: 1,
    coordinate_transformation_mode: 'half_pixel',
  });
  node('Cast', [small], 'image', { to: FLOAT });
  const exact = node('Cast', [batch], 'exact', { to: FLOAT });
  const fitted = resize(exact, 'fitted', { coordinate_transformation_mode: 'align_corners' });
  const start = node('Div', [fitted, floats('white', [255])], 'start');

  const limits = [floats('relu/min', [0]), floats('relu/max', [6])];
  const activation = { relu: 'Relu', softmax: 'Softmax' };
  const results = new Map();
  const padded = new Set();
  const { config } = modelTopology.model_config;
  for (const { class_name: type, name, config: layer, inbound_nodes: from } of config.layers) {
    const inputs = (from[0] ?? []).map(([input]) => results.get(input));
    const [input] = inputs;
    let result;
    switch (type) {
      case 'InputLayer':
        result = start;
        break;
      case 'ZeroPadding2D':
        if (`${layer.padding}` !== '0,1,0,1') throw new Error(`Unexpected padding: ${name}`);
        // Done by the convolution after it.
        padded.add((result = input));
        break;
      case 'Conv2D':
      case 'DepthwiseConv2D': {
        const deep = type === 'DepthwiseConv2D';
        const kernel = `${name}/${deep ? 'depthwise_kernel' : 'kernel'}`;
        const { shape } = weights.get(kernel);
        const side = layer.padding === 'same' ? (shape[0] - 1) / 2 : 0;
        if (layer.padding === 'same' && layer.strides[0] !== 1) throw new Error(`Uneven: ${name}`);
        result = node('Conv', [input, weight(kernel, deep ? [2, 3, 0, 1] : [3, 2, 0, 1])], name, {
          strides: layer.strides,
          pads: padded.has(input) ? [0, 0, 1, 1] : [side, side, side, side],
          group: deep ? shape[2] : 1,
        });
        break;
      }
      case 'BatchNormalization': {
        const parts = ['gamma', 'beta', 'moving_mean', 'moving_variance'];
        const values = parts.map((part) => weight(`${name}/${part}`));
        result = node('BatchNormalization', [input, ...values], name, { epsilon: layer.epsilon });
        break;
      }
      case 'ReLU':
        if (layer.max_value !== 6) throw new Error(`Unexpected limit: ${name}`);
        result = node('Clip', [input, ...limits], name);
        break;
      case 'Add':
        result = node('Add', inputs, name);
        break;
      case 'AveragePooling2D':
        result = node('AveragePool', [input], name, {
          kernel_shape: layer.pool_size,
          strides: layer.strides,
        });
        break;
      case 'Flatten':
        // One number for each channel here, so the order of the axes does not matter.
        result = node('Flatten', [input], name);
        break;
      case 'Dropout':
        result = input;
        break;
      case 'Dense': {
        const values = [weight(`${name}/kernel`), weight(`${name}/bias`)];
        const sum = node('Gemm', [input, ...values], `${name}/sum`);
        result = node(activation[layer.activation], [sum], name);
        break;
      }
      default:
        throw new Error(`Unknown layer: ${type}`);
    }
    results.set(name, result);
  }
  if (weights.size) throw new Error(`Unused weights: ${[...weights.keys()]}`);

  // Drawing, Hentai, Neutral, Porn, Sexy: see interpretMediaProbabilities.
  const probabilities = results.get(config.output_layers[0][0]);
  const chosen = node('Gather', [probabilities, ints('classes', [1, 3, 4])], 'chosen', { axis: 1 });
  node('ReduceSum', [chosen, ints('one', [1])], 'sexual', { keepdims: 0 });

  const value = (field, name, type, dims) => {
    const shape = dims.map((dim) =>
      message(1, typeof dim === 'string' ? bytes(2, dim) : int(1, dim)),
    );
    return message(
      field,
      bytes(1, name),
      message(2, message(1, int(1, type), message(2, ...shape))),
    );
  };
  graph.push(
    bytes(2, 'pictures'),
    value(11, 'pixels', UINT8, ['height', 'width', 4]),
    value(12, 'sexual', FLOAT, [1]),
    value(12, 'image', FLOAT, [1, 3, 224, 224]),
  );
  return Buffer.concat([int(1, 8), message(7, ...graph), message(8, bytes(1, ''), int(2, 18))]);
}

if (process.argv[1] && resolve(process.argv[1]) === import.meta.filename) {
  writeFileSync(process.argv[2], convert());
}
