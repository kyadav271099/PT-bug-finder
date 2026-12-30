package com.perfetto.ptbugfinder.compat

import android.content.Context
import android.content.pm.PackageManager
import android.net.Uri
import android.os.Build
import androidx.core.content.ContextCompat

/**
 * Runtime guard for Android 17 (API 37) `ACCESS_LOCAL_NETWORK`.
 * Requested strictly on API 37+ and ONLY when contacting a private RFC1918 / `.local` LAN AI server.
 */
object LocalNetworkPermissionHelper {

    const val PERMISSION_ACCESS_LOCAL_NETWORK: String = "android.permission.ACCESS_LOCAL_NETWORK"

    /** Returns true if `baseUrl` targets a private LAN host (not loopback or public internet). */
    fun isPrivateLanEndpoint(baseUrl: String): Boolean {
        val host = runCatching { Uri.parse(baseUrl.trim()).host?.lowercase().orEmpty() }.getOrDefault("")
        if (host.isEmpty() || host == "localhost" || host == "127.0.0.1" || host == "::1") {
            return false
        }
        if (host.endsWith(".local") || host == "10.0.2.2") {
            return true
        }
        val parts = host.split('.')
        if (parts.size != 4) return false
        val octets = parts.map { it.toIntOrNull() ?: return false }
        if (octets.any { it !in 0..255 }) return false
        val (a, b) = octets[0] to octets[1]
        return when {
            a == 10 -> true
            a == 172 && b in 16..31 -> true
            a == 192 && b == 168 -> true
            a == 169 && b == 254 -> true
            else -> false
        }
    }

    /** Returns true when no permission is needed (API < 37 or non-LAN host) or already granted. */
    fun hasPermissionForEndpoint(context: Context, baseUrl: String): Boolean {
        if (Build.VERSION.SDK_INT < 37) {
            return true
        }
        if (!isPrivateLanEndpoint(baseUrl)) {
            return true
        }
        return ContextCompat.checkSelfPermission(
            context,
            PERMISSION_ACCESS_LOCAL_NETWORK,
        ) == PackageManager.PERMISSION_GRANTED
    }

    fun shouldRequestPermission(context: Context, baseUrl: String): Boolean {
        return Build.VERSION.SDK_INT >= 37 &&
            isPrivateLanEndpoint(baseUrl) &&
            !hasPermissionForEndpoint(context, baseUrl)
    }
}
