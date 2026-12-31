package net.mqvi.app

import android.security.keystore.KeyGenParameterSpec
import android.security.keystore.KeyProperties
import android.util.AtomicFile
import com.facebook.react.BaseReactPackage
import com.facebook.react.bridge.NativeModule
import com.facebook.react.bridge.Promise
import com.facebook.react.bridge.ReactApplicationContext
import com.facebook.react.module.model.ReactModuleInfo
import com.facebook.react.module.model.ReactModuleInfoProvider
import java.io.File
import java.security.KeyStore
import java.security.SecureRandom
import java.util.concurrent.Executors
import javax.crypto.Cipher
import javax.crypto.KeyGenerator
import javax.crypto.SecretKey
import javax.crypto.spec.GCMParameterSpec
import net.mqvi.app.spec.NativeClassifierSpec
import net.mqvi.app.spec.NativeSpeechSpec
import net.mqvi.app.spec.NativeVaultSpec
import org.json.JSONObject

/**
 * Hands requests to the Rust key vault (mobile/core). Each vault has its own
 * key, which is stored encrypted with a key that never leaves the Keystore.
 */
class Vault(context: ReactApplicationContext) : NativeVaultSpec(context) {
  private val folder = File(context.noBackupFilesDir, "vaults")
  private val opened = HashSet<String>()
  // One at a time: a large file is held in memory while it is worked on.
  private val background = Executors.newSingleThreadExecutor()

  @Synchronized
  override fun call(name: String, request: String): String {
    // The name becomes a file name.
    if (!NAME.matches(name)) return failure("invalid_vault_name")
    val path = File(folder, name)
    if (name !in opened) {
      val error =
        try {
          open(path)
        } catch (error: Exception) {
          "vault_key_unavailable: ${error.javaClass.simpleName}"
        }
      if (error != null) return failure(error)
      opened.add(name)
    }
    return nativeCall(path.path, request)
  }

  override fun work(request: String, promise: Promise) {
    background.execute {
      try {
        promise.resolve(nativeWork(request))
      } catch (error: RuntimeException) {
        promise.reject("work_failed", error)
      }
    }
  }

  override fun invalidate() {
    background.shutdown()
    super.invalidate()
  }

  private fun open(path: File): String? {
    folder.mkdirs()
    val stored = AtomicFile(File(folder, "${path.name}.key"))
    // A new key for an existing vault could not open it.
    val key =
      if (stored.baseFile.exists()) unseal(stored.readFully())
      else if (path.exists()) return "vault_key_missing"
      else ByteArray(32).also { SecureRandom().nextBytes(it); write(stored, seal(it)) }
    try {
      return nativeOpen(path.path, key)
    } finally {
      key.fill(0)
    }
  }

  private fun write(file: AtomicFile, bytes: ByteArray) {
    val stream = file.startWrite()
    try {
      stream.write(bytes)
      file.finishWrite(stream)
    } catch (error: Exception) {
      file.failWrite(stream)
      throw error
    }
  }

  private fun seal(key: ByteArray): ByteArray {
    val cipher = Cipher.getInstance(CIPHER).apply { init(Cipher.ENCRYPT_MODE, keystoreKey()) }
    return cipher.iv + cipher.doFinal(key)
  }

  private fun unseal(sealed: ByteArray): ByteArray {
    val iv = GCMParameterSpec(128, sealed, 0, IV_SIZE)
    val cipher = Cipher.getInstance(CIPHER).apply { init(Cipher.DECRYPT_MODE, keystoreKey(), iv) }
    return cipher.doFinal(sealed, IV_SIZE, sealed.size - IV_SIZE)
  }

  private fun keystoreKey(): SecretKey {
    val store = KeyStore.getInstance("AndroidKeyStore").apply { load(null) }
    (store.getKey(ALIAS, null) as SecretKey?)?.let { return it }
    val purposes = KeyProperties.PURPOSE_ENCRYPT or KeyProperties.PURPOSE_DECRYPT
    return KeyGenerator.getInstance(KeyProperties.KEY_ALGORITHM_AES, "AndroidKeyStore")
      .apply {
        init(
          KeyGenParameterSpec.Builder(ALIAS, purposes)
            .setBlockModes(KeyProperties.BLOCK_MODE_GCM)
            .setEncryptionPaddings(KeyProperties.ENCRYPTION_PADDING_NONE)
            .setKeySize(256)
            .build()
        )
      }
      .generateKey()
  }

  private fun failure(code: String) = JSONObject().put("error", code).toString()

  companion object {
    private const val ALIAS = "hichat-vault"
    private const val CIPHER = "AES/GCM/NoPadding"
    private const val IV_SIZE = 12
    private val NAME = Regex("[0-9a-f]{64}")

    init {
      System.loadLibrary("hichat_mobile_core")
    }

    // mobile/core/src/android.rs
    @JvmStatic private external fun nativeOpen(path: String, key: ByteArray): String?

    @JvmStatic private external fun nativeCall(path: String, request: String): String

    @JvmStatic private external fun nativeWork(request: String): String
  }
}

class HiChatPackage : BaseReactPackage() {
  override fun getModule(name: String, context: ReactApplicationContext): NativeModule? =
    when (name) {
      NativeVaultSpec.NAME -> Vault(context)
      NativeSpeechSpec.NAME -> Speech(context)
      NativeClassifierSpec.NAME -> Classifier(context)
      VoiceCall.NAME -> VoiceCall(context)
      else -> null
    }

  override fun getReactModuleInfoProvider() = ReactModuleInfoProvider {
    fun info(name: String, type: Class<*>, turbo: Boolean) =
      name to ReactModuleInfo(name, type.name, false, false, false, turbo)
    mapOf(
      info(NativeVaultSpec.NAME, Vault::class.java, true),
      info(NativeSpeechSpec.NAME, Speech::class.java, true),
      info(NativeClassifierSpec.NAME, Classifier::class.java, true),
      info(VoiceCall.NAME, VoiceCall::class.java, false),
    )
  }
}
