#import <React/RCTBridgeModule.h>
#import <React/RCTInvalidating.h>
#import <React/RCTUtils.h>
#import <ReplayKit/ReplayKit.h>

static NSString *const kStarted = @"net.mqvi.app.broadcast.started";

/** Asks the person to let HiChatBroadcast record the screen, and says when it does. */
@interface ScreenBroadcast : NSObject <RCTBridgeModule, RCTInvalidating>
- (void)started;
@end

static void broadcastStarted(
    CFNotificationCenterRef center, void *observer, CFNotificationName name, const void *object, CFDictionaryRef info)
{
  ScreenBroadcast *module = (__bridge ScreenBroadcast *)observer;
  dispatch_async(dispatch_get_main_queue(), ^{
    [module started];
  });
}

@implementation ScreenBroadcast {
  RPSystemBroadcastPickerView *_picker;
  RCTPromiseResolveBlock _resolve;
  RCTPromiseRejectBlock _reject;
}

RCT_EXPORT_MODULE()

+ (BOOL)requiresMainQueueSetup
{
  return NO;
}

- (dispatch_queue_t)methodQueue
{
  return dispatch_get_main_queue();
}

RCT_EXPORT_METHOD(start : (RCTPromiseResolveBlock)resolve reject : (RCTPromiseRejectBlock)reject)
{
  [self stopWaiting:@"cancelled"];
  _resolve = resolve;
  _reject = reject;
  NSDictionary *info = NSBundle.mainBundle.infoDictionary;
  NSString *group = info[@"RTCAppGroupIdentifier"];
  UIWindow *window = RCTKeyWindow();
  // Without the shared folder the recording could not reach the app.
  if (TARGET_OS_SIMULATOR || !window ||
      ![NSFileManager.defaultManager containerURLForSecurityApplicationGroupIdentifier:group]) {
    [self stopWaiting:@"unavailable"];
    return;
  }

  CFNotificationCenterAddObserver(
      CFNotificationCenterGetDarwinNotifyCenter(),
      (__bridge const void *)self,
      broadcastStarted,
      (__bridge CFStringRef)kStarted,
      NULL,
      CFNotificationSuspensionBehaviorDeliverImmediately);

  // Apple offers only its own button for this; it is pressed for the person, out of sight.
  _picker = [[RPSystemBroadcastPickerView alloc] initWithFrame:CGRectMake(-100, -100, 50, 50)];
  _picker.preferredExtension = info[@"RTCScreenSharingExtension"];
  _picker.showsMicrophoneButton = NO;
  [window addSubview:_picker];
  for (UIView *view in _picker.subviews) {
    if ([view isKindOfClass:UIButton.class]) {
      [(UIButton *)view sendActionsForControlEvents:UIControlEventTouchUpInside];
      return;
    }
  }
  [self stopWaiting:@"unavailable"];
}

RCT_EXPORT_METHOD(cancel)
{
  [self stopWaiting:@"cancelled"];
}

- (void)started
{
  RCTPromiseResolveBlock resolve = _resolve;
  [self forget];
  if (resolve) {
    resolve(nil);
  }
}

- (void)stopWaiting:(NSString *)reason
{
  RCTPromiseRejectBlock reject = _reject;
  [self forget];
  if (reject) {
    reject(reason, @"The screen is not recorded", nil);
  }
}

- (void)forget
{
  CFNotificationCenterRemoveObserver(
      CFNotificationCenterGetDarwinNotifyCenter(),
      (__bridge const void *)self,
      (__bridge CFStringRef)kStarted,
      NULL);
  [_picker removeFromSuperview];
  _picker = nil;
  _resolve = nil;
  _reject = nil;
}

- (void)invalidate
{
  dispatch_async(dispatch_get_main_queue(), ^{
    [self stopWaiting:@"cancelled"];
  });
}

@end
