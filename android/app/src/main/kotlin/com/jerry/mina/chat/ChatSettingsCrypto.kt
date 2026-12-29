package com.jerry.mina.chat

import android.security.keystore.KeyGenParameterSpec
import android.security.keystore.KeyProperties
import java.io.IOException
import java.security.KeyStore
import javax.crypto.Cipher
import javax.crypto.KeyGenerator
import javax.crypto.SecretKey
import javax.crypto.spec.GCMParameterSpec

internal const val SETTINGS_IV_LENGTH = 12
internal const val SETTINGS_TAG_LENGTH = 16

/**
 * 设置文件的加解密边界：输出随机 IV || 密文（含认证标签）。
 * 生产实现使用 Android Keystore 中不可导出的 AES-256-GCM 密钥，JVM 测试注入替身。
 */
internal interface SettingsCipher {
    /**
     * [requireExistingKey] 为 true 时只允许复用已有密钥（旧配置可读时不能换钥），
     * 否则允许在密钥缺失或不可用时重建。
     */
    fun encrypt(plaintext: ByteArray, aad: ByteArray, requireExistingKey: Boolean): ByteArray

    fun decrypt(sealed: ByteArray, aad: ByteArray): ByteArray
}

internal class AndroidKeystoreCipher(
    private val alias: String = KEY_ALIAS,
) : SettingsCipher {
    override fun encrypt(plaintext: ByteArray, aad: ByteArray, requireExistingKey: Boolean): ByteArray {
        val key = obtainKey(requireExistingKey)
        return try {
            encryptWith(key, plaintext, aad)
        } catch (e: Exception) {
            if (requireExistingKey) throw e
            // 旧配置缺失或不可读时，已有密钥若已不可用，丢弃并重建一次。
            deleteKey()
            encryptWith(generateKey(), plaintext, aad)
        }
    }

    private fun encryptWith(key: SecretKey, plaintext: ByteArray, aad: ByteArray): ByteArray {
        val cipher = Cipher.getInstance(TRANSFORMATION)
        cipher.init(Cipher.ENCRYPT_MODE, key)
        cipher.updateAAD(aad)
        val iv = cipher.iv
        if (iv.size != SETTINGS_IV_LENGTH) throw IOException("unexpected iv length")
        return iv + cipher.doFinal(plaintext)
    }

    override fun decrypt(sealed: ByteArray, aad: ByteArray): ByteArray {
        if (sealed.size < SETTINGS_IV_LENGTH + SETTINGS_TAG_LENGTH) {
            throw IOException("sealed settings too short")
        }
        val key = loadKey() ?: throw IOException("missing settings key")
        val cipher = Cipher.getInstance(TRANSFORMATION)
        cipher.init(
            Cipher.DECRYPT_MODE,
            key,
            GCMParameterSpec(SETTINGS_TAG_LENGTH * 8, sealed, 0, SETTINGS_IV_LENGTH),
        )
        cipher.updateAAD(aad)
        return cipher.doFinal(sealed, SETTINGS_IV_LENGTH, sealed.size - SETTINGS_IV_LENGTH)
    }

    private fun keyStore(): KeyStore = KeyStore.getInstance(KEYSTORE).apply { load(null) }

    private fun loadKey(): SecretKey? = try {
        keyStore().getKey(alias, null) as? SecretKey
    } catch (_: Exception) {
        null
    }

    private fun obtainKey(requireExistingKey: Boolean): SecretKey {
        val store = keyStore()
        val existing = try {
            store.getKey(alias, null) as? SecretKey
        } catch (_: Exception) {
            null
        }
        if (existing != null) return existing
        if (requireExistingKey) throw IOException("missing settings key")
        // 旧配置缺失或不可读时才允许重建密钥；旧配置可读时不会走到这里。
        deleteKey(store)
        return generateKey()
    }

    private fun deleteKey(store: KeyStore = keyStore()) {
        try {
            store.deleteEntry(alias)
        } catch (_: Exception) {
            // 删除失败不阻断后面的生成尝试；最终失败会由生成抛出并映射为存储错误。
        }
    }

    private fun generateKey(): SecretKey {
        val generator = KeyGenerator.getInstance(KeyProperties.KEY_ALGORITHM_AES, KEYSTORE)
        generator.init(
            KeyGenParameterSpec.Builder(alias, KeyProperties.PURPOSE_ENCRYPT or KeyProperties.PURPOSE_DECRYPT)
                .setBlockModes(KeyProperties.BLOCK_MODE_GCM)
                .setEncryptionPaddings(KeyProperties.ENCRYPTION_PADDING_NONE)
                .setKeySize(256)
                .setUserAuthenticationRequired(false)
                .setRandomizedEncryptionRequired(true)
                .build(),
        )
        return generator.generateKey()
    }

    private companion object {
        const val KEYSTORE = "AndroidKeyStore"
        const val KEY_ALIAS = "mina_chat_settings_v1"
        const val TRANSFORMATION = "AES/GCM/NoPadding"
    }
}
