#import "HiChatSpeech.h"

#import <AVFoundation/AVFoundation.h>

@implementation HiChatSpeech {
  AVSpeechSynthesizer *_voice;
}

+ (NSString *)moduleName {
  return @"Speech";
}

- (std::shared_ptr<facebook::react::TurboModule>)getTurboModule:
    (const facebook::react::ObjCTurboModule::InitParams &)params {
  return std::make_shared<facebook::react::NativeSpeechSpecJSI>(params);
}

- (void)speak:(NSString *)text language:(NSString *)language rate:(double)rate {
  dispatch_async(dispatch_get_main_queue(), ^{
    if (!self->_voice) {
      self->_voice = [AVSpeechSynthesizer new];
      // A call keeps its own audio session.
      self->_voice.usesApplicationAudioSession = NO;
    }
    AVSpeechUtterance *line = [AVSpeechUtterance speechUtteranceWithString:text];
    line.voice = [AVSpeechSynthesisVoice voiceWithLanguage:language];
    float wanted = AVSpeechUtteranceDefaultSpeechRate * (float)rate;
    line.rate = MIN(MAX(wanted, AVSpeechUtteranceMinimumSpeechRate),
                    AVSpeechUtteranceMaximumSpeechRate);
    [self->_voice speakUtterance:line];
  });
}

- (void)stop {
  dispatch_async(dispatch_get_main_queue(), ^{
    [self->_voice stopSpeakingAtBoundary:AVSpeechBoundaryImmediate];
  });
}

- (void)invalidate {
  [self stop];
}

@end
