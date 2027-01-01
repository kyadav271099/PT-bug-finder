package com.perfetto.ptbugfinder.storage

import android.content.Context
import android.content.SharedPreferences
import android.security.keystore.KeyGenParameterSpec
import android.security.keystore.KeyProperties
import android.util.Base64
import java.nio.charset.StandardCharsets
import java.security.KeyStore
import javax.crypto.Cipher
import javax.crypto.KeyGenerator
import javax.crypto.SecretKey
import javax.crypto.spec.GCMParameterSpec

/**
 * Single-key Android Keystore AES-256-GCM secret vault.
 *
 * Strictly reuses ONE master key alias (`ptbf_master_aes_key`) across all AI providers
 * to avoid Android 17 Keystore `ERROR_TOO_MANY_KEYS` exhaustion.
 *
 * `SharedPreferences` and `KeyStore` initialization are deferred lazily and cached in memory
 * so constructing this class on the main thread performs zero disk or Binder I/O.
 */
class SecureKeyStore(context: Context) {

    private val appContext: Context = context.applicationContext

    private val prefs: SharedPreferences by lazy(LazyThreadSafetyMode.SYNCHRONIZED) {
        appContext.getSharedPreferences(PREFS_NAME, Context.MODE_PRIVATE)
    }

    @Volatile
    private var cachedMasterKey: SecretKey? = null

    fun saveSecret(slot: String, plaintext: String) {
        if (plaintext.isEmpty()) {
            prefs.edit().remove(slot).apply()
            return
        }
        val key = getOrCreateMasterKey() ?: return
        val encrypted = runCatching {
            val cipher = Cipher.getInstance(TRANSFORMATION)
            cipher.init(Cipher.ENCRYPT_MODE, key)
            val iv = cipher.iv
            val ct = cipher.doFinal(plaintext.toByteArray(StandardCharsets.UTF_8))
            val packed = ByteArray(1 + iv.size + ct.size)
            packed[0] = iv.size.toByte()
            System.arraycopy(iv, 0, packed, 1, iv.size)
            System.arraycopy(ct, 0, packed, 1 + iv.size, ct.size)
            Base64.encodeToString(packed, Base64.NO_WRAP)
        }.getOrNull() ?: return
        prefs.edit().putString(slot, encrypted).apply()
    }

    fun loadSecret(slot: String): String {
        val encoded = prefs.getString(slot, null) ?: return ""
        val key = getOrCreateMasterKey() ?: return ""
        return runCatching {
            val packed = Base64.decode(encoded, Base64.NO_WRAP)
            if (packed.size < 2) return ""
            val ivLen = packed[0].toInt() and 0xFF
            if (packed.size <= 1 + ivLen) return ""
            val iv = packed.copyOfRange(1, 1 + ivLen)
            val ct = packed.copyOfRange(1 + ivLen, packed.size)
            val cipher = Cipher.getInstance(TRANSFORMATION)
            cipher.init(Cipher.DECRYPT_MODE, key, GCMParameterSpec(GCM_TAG_BITS, iv))
            String(cipher.doFinal(ct), StandardCharsets.UTF_8)
        }.getOrDefault("")
    }

    fun saveSetting(key: String, value: String) {
        prefs.edit().putString("cfg_$key", value).apply()
    }

    fun loadSetting(key: String, default: String = ""): String {
        return prefs.getString("cfg_$key", default) ?: default
    }

    @Synchronized
    private fun getOrCreateMasterKey(): SecretKey? {
        cachedMasterKey?.let { return it }
        val resolved = runCatching {
            val ks = KeyStore.getInstance(KEYSTORE_PROVIDER).apply { load(null) }
            val existing = ks.getKey(MASTER_KEY_ALIAS, null) as? SecretKey
            if (existing != null) return@runCatching existing

            val gen = KeyGenerator.getInstance(KeyProperties.KEY_ALGORITHM_AES, KEYSTORE_PROVIDER)
            val spec = KeyGenParameterSpec.Builder(
                MASTER_KEY_ALIAS,
                KeyProperties.PURPOSE_ENCRYPT or KeyProperties.PURPOSE_DECRYPT,
            )
                .setBlockModes(KeyProperties.BLOCK_MODE_GCM)
                .setEncryptionPaddings(KeyProperties.ENCRYPTION_PADDING_NONE)
                .setKeySize(256)
                .setRandomizedEncryptionRequired(true)
                .build()
            gen.init(spec)
            gen.generateKey()
        }.getOrNull()
        cachedMasterKey = resolved
        return resolved
    }

    companion object {
        private const val KEYSTORE_PROVIDER = "AndroidKeyStore"
        private const val MASTER_KEY_ALIAS = "ptbf_master_aes_key"
        private const val TRANSFORMATION = "AES/GCM/NoPadding"
        private const val GCM_TAG_BITS = 128
        private const val PREFS_NAME = "ptbf_secure_vault"
    }
}
