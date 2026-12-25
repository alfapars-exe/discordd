#import "HiChatVault.h"

#import <Security/Security.h>

// core/src/c_api.rs
extern "C" {
char *hichat_vault_open(const char *path, const uint8_t *key);
char *hichat_vault_call(const char *path, const char *request);
char *hichat_vault_work(const char *request);
void hichat_vault_free(char *text);
}

static NSString *failure(NSString *code) {
  return [NSString stringWithFormat:@"{\"error\":\"%@\"}", code];
}

static NSString *take(char *text) {
  NSString *copy = [NSString stringWithUTF8String:text];
  hichat_vault_free(text);
  return copy;
}

@implementation HiChatVault {
  NSMutableDictionary<NSString *, NSString *> *_paths;
}

+ (NSString *)moduleName {
  return @"Vault";
}

- (instancetype)init {
  if (self = [super init]) _paths = [NSMutableDictionary new];
  return self;
}

- (std::shared_ptr<facebook::react::TurboModule>)getTurboModule:
    (const facebook::react::ObjCTurboModule::InitParams &)params {
  return std::make_shared<facebook::react::NativeVaultSpecJSI>(params);
}

- (NSString *)call:(NSString *)name request:(NSString *)request {
  @synchronized(self) {
    NSString *path = _paths[name];
    if (!path) {
      NSString *error = nil;
      path = [self open:name error:&error];
      if (!path) return failure(error);
      _paths[name] = path;
    }
    return take(hichat_vault_call(path.fileSystemRepresentation, request.UTF8String));
  }
}

- (void)work:(NSString *)request
     resolve:(RCTPromiseResolveBlock)resolve
      reject:(RCTPromiseRejectBlock)reject {
  dispatch_async(dispatch_get_global_queue(QOS_CLASS_USER_INITIATED, 0), ^{
    resolve(take(hichat_vault_work(request.UTF8String)));
  });
}

/** The path of the opened vault, or nil and an error code. */
- (NSString *)open:(NSString *)name error:(NSString **)error {
  // The name becomes a file name.
  if ([name rangeOfString:@"^[0-9a-f]{64}$" options:NSRegularExpressionSearch].location ==
      NSNotFound) {
    *error = @"invalid_vault_name";
    return nil;
  }
  NSFileManager *files = NSFileManager.defaultManager;
  NSURL *folder = [[files URLsForDirectory:NSApplicationSupportDirectory
                                 inDomains:NSUserDomainMask]
                       .firstObject URLByAppendingPathComponent:@"vaults"];
  if (![files createDirectoryAtURL:folder
          withIntermediateDirectories:YES
                           attributes:nil
                                error:nil]) {
    *error = @"vault_folder_unavailable";
    return nil;
  }
  // The key never leaves this phone, so a copy elsewhere could not be opened.
  [folder setResourceValue:@YES forKey:NSURLIsExcludedFromBackupKey error:nil];
  NSString *path = [folder URLByAppendingPathComponent:name].path;

  NSData *key = [self keyFor:name create:![files fileExistsAtPath:path]];
  if (key.length != 32) {
    *error = @"vault_key_unavailable";
    return nil;
  }
  char *failed =
      hichat_vault_open(path.fileSystemRepresentation, static_cast<const uint8_t *>(key.bytes));
  if (failed) {
    *error = take(failed);
    return nil;
  }
  return path;
}

- (NSData *)keyFor:(NSString *)name create:(BOOL)create {
  NSDictionary *item = @{
    (id)kSecClass : (id)kSecClassGenericPassword,
    (id)kSecAttrService : @"net.mqvi.app.vault",
    (id)kSecAttrAccount : name,
  };
  NSMutableDictionary *query = [item mutableCopy];
  query[(id)kSecReturnData] = @YES;
  CFTypeRef found = nullptr;
  OSStatus status = SecItemCopyMatching((__bridge CFDictionaryRef)query, &found);
  if (status == errSecSuccess) return (__bridge_transfer NSData *)found;
  if (status != errSecItemNotFound || !create) return nil;

  NSMutableData *key = [NSMutableData dataWithLength:32];
  if (SecRandomCopyBytes(kSecRandomDefault, key.length, key.mutableBytes) != errSecSuccess) {
    return nil;
  }
  NSMutableDictionary *added = [item mutableCopy];
  added[(id)kSecValueData] = key;
  added[(id)kSecAttrAccessible] = (id)kSecAttrAccessibleAfterFirstUnlockThisDeviceOnly;
  return SecItemAdd((__bridge CFDictionaryRef)added, nullptr) == errSecSuccess ? key : nil;
}

@end
