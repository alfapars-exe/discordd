#import "HiChatClassifier.h"

#import <Accelerate/Accelerate.h>
#import <ImageIO/ImageIO.h>
#if __has_include(<onnxruntime_objc/onnxruntime.h>)
#import <onnxruntime_objc/onnxruntime.h>
#else
#import <onnxruntime.h>
#endif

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

static NSArray<NSNumber *> *Numbers(ORTValue *value) {
  NSMutableData *data = [value tensorDataWithError:nil];
  NSMutableArray *numbers = [NSMutableArray array];
  const float *each = (const float *)data.bytes;
  for (NSUInteger index = 0; index < data.length / sizeof(float); index++) {
    [numbers addObject:@(each[index])];
  }
  return numbers;
}

@implementation HiChatClassifier {
  // Everything below is used on this queue only.
  dispatch_queue_t _queue;
  ORTEnv *_environment;
  ORTSession *_first;
  ORTSession *_second;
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
      answer = [self look:path];
    }
    if (answer) {
      resolve(answer);
    } else {
      reject(@"E_PICTURE", @"The picture cannot be classified", nil);
    }
    NSUInteger use = ++self->_uses;
    dispatch_after(dispatch_time(DISPATCH_TIME_NOW, 10 * NSEC_PER_SEC), self->_queue, ^{
      if (use != self->_uses) return;
      self->_first = nil;
      self->_second = nil;
    });
  });
}

- (ORTSession *)load:(NSString *)name {
  NSString *path = [NSBundle.mainBundle pathForResource:name ofType:@"onnx"];
  if (!path) return nil;
  return [[ORTSession alloc] initWithEnv:_environment
                               modelPath:path
                          sessionOptions:nil
                                   error:nil];
}

- (NSDictionary *)look:(NSString *)path {
  size_t width = 0, height = 0;
  NSMutableData *pixels = Pixels(path, &width, &height);
  if (!pixels) return nil;
  if (!_environment) {
    _environment = [[ORTEnv alloc] initWithLoggingLevel:ORTLoggingLevelWarning error:nil];
  }
  if (!_environment) return nil;
  if (!_first) _first = [self load:@"sexual"];
  if (!_second) _second = [self load:@"disturbing"];
  ORTValue *input = [[ORTValue alloc] initWithTensorData:pixels
                                             elementType:ORTTensorElementDataTypeUInt8
                                                   shape:@[ @(height), @(width), @4 ]
                                                   error:nil];
  if (!_first || !input) return nil;
  NSDictionary<NSString *, ORTValue *> *found =
      [_first runWithInputs:@{@"pixels" : input}
                outputNames:[NSSet setWithObjects:@"sexual", @"image", nil]
                 runOptions:nil
                      error:nil];
  ORTValue *sexual = found[@"sexual"], *image = found[@"image"];
  NSNumber *share = sexual ? Numbers(sexual).firstObject : nil;
  if (!share) return nil;
  ORTValue *rest;
  if (_second && image) {
    rest = [_second runWithInputs:@{@"image" : image}
                      outputNames:[NSSet setWithObject:@"probabilities"]
                       runOptions:nil
                            error:nil][@"probabilities"];
  }
  return @{@"sexual" : share, @"disturbing" : rest ? Numbers(rest) : @[]};
}

@end
