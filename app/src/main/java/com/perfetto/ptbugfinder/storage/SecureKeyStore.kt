package com.perfetto.ptbugfinder.storage

import android.content.Context
import android.content.SharedPreferences
import android.security.keystore.KeyGenParameterSpec
import android.security.keystore.KeyProperties
import android.util.Base64
import java.nio.charset.StandardCharsets
import java.security.KeyStore
import java.util.concurrent.ConcurrentHashMap
import javax.crypto.Cipher
import javax.crypto.KeyGenerator
import javax.crypto.SecretKey
import javax.crypto.spec.GCMParameterSpec
import kotlinx.coroutines.flow.MutableStateFlow
import kotlinx.coroutines.flow.StateFlow
import kotlinx.coroutines.flow.asStateFlow

/**
 * Single-key Android Keystore AES-256-GCM secret vault with eager off-main preload caching.
 *
 * Strictly reuses ONE master key alias (`ptbf_master_aes_key`) across all AI providers
 * to avoid Android 17 Keystore `ERROR_TOO_MANY_KEYS` exhaustion.
 *
 * Call [preload] from `PTBugFinderApp.onCreate` on `boundedIoDispatcher` so all saved settings
 * and decrypted secrets reside in memory before UI interaction, eliminating main-thread
 * `SharedPreferences` / `KeyStore` D-state I/O stalls (`PTB-0075`, `PTB-0044`, `PTB-0065`).
 */
class SecureKeyStore(context: Context) {

    private val appContext: Context = context.applicationContext

    private val prefs: SharedPreferences by lazy(LazyThreadSafetyMode.SYNCHRONIZED) {
        appContext.getSharedPreferences(PREFS_NAME, Context.MODE_PRIVATE)
    }

    private val settingsCache = ConcurrentHashMap<String, String>()
    private val secretsCache = ConcurrentHashMap<String, String>()

    @Volatile
    private var cachedMasterKey: SecretKey? = null

    @Volatile
    private var preloadedFlag: Boolean = false

    private val _isPreloaded = MutableStateFlow(false)
    val isPreloaded: StateFlow<Boolean> = _isPreloaded.asStateFlow()

    /**
     * MUST be called strictly off `Dispatchers.Main` (e.g. `PTBugFinderApp.boundedIoDispatcher`).
     * Reads all saved settings and decrypts saved API keys into in-memory caches in a single pass.
     */
    fun preload() {
        if (preloadedFlag) return
        val allEntries = runCatching { prefs.all }.getOrNull() ?: emptyMap()
        var hasEncryptedSecrets = false
        for ((k, v) in allEntries) {
            val str = v as? String ?: continue
            if (k.startsWith(CFG_PREFIX)) {
                settingsCache[k.removePrefix(CFG_PREFIX)] = str
            } else {
                hasEncryptedSecrets = true
            }
        }
        if (hasEncryptedSecrets) {
            val key = getOrCreateMasterKey()
            if (key != null) {
                for ((k, v) in allEntries) {
                    if (k.startsWith(CFG_PREFIX)) continue
                    val encoded = v as? String ?: continue
                    val decrypted = decryptWithKey(encoded, key)
                    if (decrypted.isNotEmpty()) {
                        secretsCache[k] = decrypted
                    }
                }
            }
        }
        preloadedFlag = true
        _isPreloaded.value = true
    }

    /** Zero-I/O read from in-memory cache (safe from any thread). */
    fun getCachedSetting(key: String, default: String = ""): String {
        return settingsCache[key] ?: default
    }

    /** Zero-I/O read from in-memory cache (safe from any thread). */
    fun getCachedSecret(slot: String): String {
        return secretsCache[slot] ?: ""
    }

    /** Updates in-memory cache immediately and writes encrypted value to prefs (call on IO dispatcher). */
    fun saveSecret(slot: String, plaintext: String) {
        if (plaintext.isEmpty()) {
            secretsCache.remove(slot)
            prefs.edit().remove(slot).apply()
            return
        }
        secretsCache[slot] = plaintext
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

    /**
     * Reads from in-memory cache when [preload] has completed; otherwise decrypts from disk
     * (callers outside preload must stay on `boundedIoDispatcher`).
     */
    fun loadSecret(slot: String): String {
        secretsCache[slot]?.let { return it }
        if (preloadedFlag) return ""
        val encoded = prefs.getString(slot, null) ?: return ""
        val key = getOrCreateMasterKey() ?: return ""
        val decrypted = decryptWithKey(encoded, key)
        if (decrypted.isNotEmpty()) {
            secretsCache[slot] = decrypted
        }
        return decrypted
    }

    /** Updates in-memory cache immediately and persists asynchronously via `apply()` (call on IO dispatcher). */
    fun saveSetting(key: String, value: String) {
        settingsCache[key] = value
        prefs.edit().putString("$CFG_PREFIX$key", value).apply()
    }

    /**
     * Reads from in-memory cache when [preload] has completed; otherwise reads from prefs
     * (callers outside preload must stay on `boundedIoDispatcher`).
     */
    fun loadSetting(key: String, default: String = ""): String {
        settingsCache[key]?.let { return it }
        if (preloadedFlag) return default
        val loaded = prefs.getString("$CFG_PREFIX$key", default) ?: default
        settingsCache[key] = loaded
        return loaded
    }

    private fun decryptWithKey(encoded: String, key: SecretKey): String {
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
        private const val CFG_PREFIX = "cfg_"
    }
}
