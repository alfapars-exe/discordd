#import "HiChatClassifier.h"

#import <AVFoundation/AVFoundation.h>
#import <Accelerate/Accelerate.h>
#import <ImageIO/ImageIO.h>
#import <onnxruntime/onnxruntime_cxx_api.h>

#import <algorithm>
#import <array>
#import <cmath>
#import <memory>
#import <stdexcept>
#import <vector>

static const unsigned long long kMostBytes = 12 * 1024 * 1024;
static const size_t kMostPixels = 4000000;

/** The functions named Create answer with something the caller releases, or NULL. */
static CGImageSourceRef CreateSource(NSString *path) {
  NSDictionary *about = [NSFileManager.defaultManager attributesOfItemAtPath:path error:nil];
  if (!about || about.fileSize > kMostBytes) return NULL;
  return CGImageSourceCreateWithURL((__bridge CFURLRef)[NSURL fileURLWithPath:path], NULL);
}

static CGImageRef CreatePicture(NSString *path) {
  CGImageSourceRef source = CreateSource(path);
  if (!source) return NULL;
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
  return image;
}

/** One frame of an animation, with what earlier frames left of it. */
static CGImageRef CreateFrame(NSString *path, size_t index, size_t count) {
  CGImageSourceRef source = CreateSource(path);
  if (!source) return NULL;
  CGImageRef image = NULL;
  if (index < count && CGImageSourceGetCount(source) == count &&
      CGImageSourceGetStatusAtIndex(source, index) == kCGImageStatusComplete) {
    image = CGImageSourceCreateImageAtIndex(source, index, NULL);
  }
  CFRelease(source);
  return image;
}

/** A video that never loads anything from elsewhere, whatever its file says. */
static AVURLAsset *Video(NSString *path) {
  return [AVURLAsset URLAssetWithURL:[NSURL fileURLWithPath:path]
                             options:@{
                               AVURLAssetReferenceRestrictionsKey :
                                   @(AVAssetReferenceRestrictionForbidAll)
                             }];
}

static CGImageRef CreateVideoFrame(NSString *path, double seconds) {
  AVURLAsset *video = Video(path);
  AVAssetTrack *track = [video tracksWithMediaType:AVMediaTypeVideo].firstObject;
  if (!track) return NULL;
  // Sound may start before the picture and last longer; the nearest picture is seen then.
  double start = CMTimeGetSeconds(track.timeRange.start);
  double end = CMTimeGetSeconds(CMTimeRangeGetEnd(track.timeRange));
  if (!std::isfinite(start) || !std::isfinite(end)) return NULL;
  double time = std::max(start, std::min(seconds, end - 0.001));
  AVAssetImageGenerator *generator = [AVAssetImageGenerator assetImageGeneratorWithAsset:video];
  generator.appliesPreferredTrackTransform = YES;
  generator.requestedTimeToleranceBefore = kCMTimeZero;
  generator.requestedTimeToleranceAfter = kCMTimeZero;
  return [generator copyCGImageAtTime:CMTimeMakeWithSeconds(time, 600000)
                           actualTime:NULL
                                error:nil];
}

/** Red, green, blue, alpha, with the alpha taken out of the colours, as a canvas does. */
static NSMutableData *Pixels(CGImageRef image, size_t *width, size_t *height) {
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
  [self answer:^{ return [self look:CreatePicture(path)]; } resolve:resolve reject:reject];
}

- (void)classifyFrame:(NSString *)path
                index:(double)index
           frameCount:(double)frameCount
                width:(double)width
               height:(double)height
              resolve:(RCTPromiseResolveBlock)resolve
               reject:(RCTPromiseRejectBlock)reject {
  [self answer:^{
    CGImageRef image = CreateFrame(path, (size_t)index, (size_t)frameCount);
    return [self look:image width:width height:height];
  } resolve:resolve reject:reject];
}

- (void)videoInfo:(NSString *)path
          resolve:(RCTPromiseResolveBlock)resolve
           reject:(RCTPromiseRejectBlock)reject {
  [self answer:^NSDictionary * {
    AVURLAsset *video = Video(path);
    AVAssetTrack *track = [video tracksWithMediaType:AVMediaTypeVideo].firstObject;
    double duration = CMTimeGetSeconds(video.duration);
    if (!track || !std::isfinite(duration)) return nil;
    CGRect seen = CGRectApplyAffineTransform(
        CGRectMake(0, 0, track.naturalSize.width, track.naturalSize.height),
        track.preferredTransform);
    return @{
      @"duration" : @(duration),
      @"width" : @(std::round(seen.size.width)),
      @"height" : @(std::round(seen.size.height)),
    };
  } resolve:resolve reject:reject];
}

- (void)classifyVideoFrame:(NSString *)path
                   seconds:(double)seconds
                     width:(double)width
                    height:(double)height
                   resolve:(RCTPromiseResolveBlock)resolve
                    reject:(RCTPromiseRejectBlock)reject {
  [self answer:^{
    return [self look:CreateVideoFrame(path, seconds) width:width height:height];
  } resolve:resolve reject:reject];
}

- (void)answer:(NSDictionary * (^)(void))work
       resolve:(RCTPromiseResolveBlock)resolve
        reject:(RCTPromiseRejectBlock)reject {
  dispatch_async(_queue, ^{
    NSDictionary *answer;
    @autoreleasepool {
      try {
        answer = work();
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

- (NSDictionary *)look:(CGImageRef)image width:(double)width height:(double)height {
  if (image && (CGImageGetWidth(image) != width || CGImageGetHeight(image) != height)) {
    CGImageRelease(image);
    return nil;
  }
  return [self look:image];
}

/** Releases the picture. */
- (NSDictionary *)look:(CGImageRef)image {
  if (!image) return nil;
  size_t width = 0, height = 0;
  NSMutableData *pixels = Pixels(image, &width, &height);
  CGImageRelease(image);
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
