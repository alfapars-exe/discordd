#import "HiChatClassifier.h"

#import <Accelerate/Accelerate.h>
#import <ImageIO/ImageIO.h>
#import <onnxruntime/onnxruntime_cxx_api.h>

#import <array>
#import <memory>
#import <stdexcept>
#import <vector>

static const unsigned long long kMostBytes = 12 * 1024 * 1024;
static const size_t kMostPixels = 4000000;

/** Red, green, blue, alpha, with the alpha taken out of the colours, as a canvas does. */
static NSMutableData *Pixels(NSString *path, size_t *width, size_t *height) {
  NSDictionary *about = [NSFileManager.defaultManager attributesOfItemAtPath:path error:nil];
  if (!about || about.fileSize > kMostBytes) return nil;
  CGImageSourceRef source =
      CGImageSourceCreateWithURL((__bridge CFURLRef)[NSURL fileURLWithPath:path], NULL);
  if (!source) return nil;
  NSDictionary *known =
      CFBridgingRelease(CGImageSourceCopyPropertiesAtIndex(source, 0, NULL));
  size_t across = [known[(id)kCGImagePropertyPixelWidth] unsignedLongValue];
  size_t down = [known[(id)kCGImagePropertyPixelHeight] unsignedLongValue];
  CGImageRef image = NULL;
  if (CGImageSourceGetCount(source) == 1 && across > 0 && down > 0 && across <= kMostPixels / down) {
    // In full size; "thumbnail" only because it is turned as the camera noted.
    image = CGImageSourceCreateThumbnailAtIndex(source, 0, (__bridge CFDictionaryRef) @{
      (id)kCGImageSourceCreateThumbnailFromImageAlways : @YES,
      (id)kCGImageSourceCreateThumbnailWithTransform : @YES,
      (id)kCGImageSourceThumbnailMaxPixelSize : @(MAX(across, down)),
    });
  }
  CFRelease(source);
  if (!image) return nil;

  *width = CGImageGetWidth(image);
  *height = CGImageGetHeight(image);
  size_t row = *width * 4;
  NSMutableData *pixels = [NSMutableData dataWithLength:row * *height];
  CGColorSpaceRef colours = CGColorSpaceCreateWithName(kCGColorSpaceSRGB);
  CGContextRef canvas = CGBitmapContextCreate(
      pixels.mutableBytes, *width, *height, 8, row, colours,
      (CGBitmapInfo)kCGImageAlphaPremultipliedLast | kCGBitmapByteOrder32Big);
  CGColorSpaceRelease(colours);
  if (canvas) CGContextDrawImage(canvas, CGRectMake(0, 0, *width, *height), image);
  CGImageRelease(image);
  if (!canvas) return nil;
  CGContextRelease(canvas);
  vImage_Buffer all = {pixels.mutableBytes, *height, *width, row};
  return vImageUnpremultiplyData_RGBA8888(&all, &all, kvImageNoFlags) == kvImageNoError ? pixels
                                                                                        : nil;
}

static NSArray<NSNumber *> *Numbers(const Ort::Value &value) {
  const float *each = value.GetTensorData<float>();
  size_t count = value.GetTensorTypeAndShapeInfo().GetElementCount();
  NSMutableArray *numbers = [NSMutableArray array];
  for (size_t index = 0; index < count; index++) [numbers addObject:@(each[index])];
  return numbers;
}

@implementation HiChatClassifier {
  // Everything below is used on this queue only.
  dispatch_queue_t _queue;
  std::unique_ptr<Ort::Env> _environment;
  std::unique_ptr<Ort::Session> _first;
  std::unique_ptr<Ort::Session> _second;
  NSUInteger _uses;
}

+ (NSString *)moduleName {
  return @"Classifier";
}

- (instancetype)init {
  if (self = [super init]) {
    _queue = dispatch_queue_create("net.mqvi.app.classifier", DISPATCH_QUEUE_SERIAL);
  }
  return self;
}

- (std::shared_ptr<facebook::react::TurboModule>)getTurboModule:
    (const facebook::react::ObjCTurboModule::InitParams &)params {
  return std::make_shared<facebook::react::NativeClassifierSpecJSI>(params);
}

- (void)classify:(NSString *)path
         resolve:(RCTPromiseResolveBlock)resolve
          reject:(RCTPromiseRejectBlock)reject {
  dispatch_async(_queue, ^{
    NSDictionary *answer;
    @autoreleasepool {
      try {
        answer = [self look:path];
      } catch (const std::exception &) {
        // The picture then stays hidden.
      }
    }
    if (answer) {
      resolve(answer);
    } else {
      reject(@"E_PICTURE", @"The picture cannot be classified", nil);
    }
    NSUInteger use = ++self->_uses;
    dispatch_after(dispatch_time(DISPATCH_TIME_NOW, 10 * NSEC_PER_SEC), self->_queue, ^{
      if (use != self->_uses) return;
      self->_first.reset();
      self->_second.reset();
    });
  });
}

- (std::unique_ptr<Ort::Session>)load:(NSString *)name {
  NSString *path = [NSBundle.mainBundle pathForResource:name ofType:@"onnx"];
  if (!path) throw std::runtime_error("The model is missing");
  return std::make_unique<Ort::Session>(*_environment, path.fileSystemRepresentation,
                                        Ort::SessionOptions());
}

- (NSDictionary *)look:(NSString *)path {
  size_t width = 0, height = 0;
  NSMutableData *pixels = Pixels(path, &width, &height);
  if (!pixels) return nil;
  if (!_environment) _environment = std::make_unique<Ort::Env>(ORT_LOGGING_LEVEL_WARNING);
  if (!_first) _first = [self load:@"sexual"];

  auto memory = Ort::MemoryInfo::CreateCpu(OrtArenaAllocator, OrtMemTypeDefault);
  std::array<int64_t, 3> shape = {(int64_t)height, (int64_t)width, 4};
  auto input = Ort::Value::CreateTensor<uint8_t>(memory, (uint8_t *)pixels.mutableBytes,
                                                 pixels.length, shape.data(), shape.size());
  const char *given[] = {"pixels"}, *wanted[] = {"sexual", "image"};
  auto found = _first->Run(Ort::RunOptions(), given, &input, 1, wanted, 2);

  NSArray *disturbing = @[];
  try {
    if (!_second) _second = [self load:@"disturbing"];
    const char *image[] = {"image"}, *classes[] = {"probabilities"};
    disturbing = Numbers(_second->Run(Ort::RunOptions(), image, &found[1], 1, classes, 1)[0]);
  } catch (const std::exception &) {
    // Without the second answer only the first kind can be cleared.
  }
  return @{@"sexual" : Numbers(found[0]).firstObject, @"disturbing" : disturbing};
}

@end
