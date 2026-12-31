#import <HiChatSpec/HiChatSpec.h>

/** Hands requests to the Rust key vault; its key is in the Keychain. */
@interface HiChatVault : NSObject <NativeVaultSpec>
@end
