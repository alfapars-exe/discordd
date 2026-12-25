package net.mqvi.app

import android.Manifest
import android.app.Notification
import android.app.NotificationChannel
import android.app.NotificationManager
import android.app.PendingIntent
import android.app.Service
import android.content.Intent
import android.content.pm.PackageManager
import android.content.pm.ServiceInfo
import android.os.Build
import android.util.Log
import androidx.core.app.NotificationCompat
import androidx.core.app.ServiceCompat
import androidx.core.content.ContextCompat
import com.facebook.react.bridge.Promise
import com.facebook.react.bridge.ReactApplicationContext
import com.facebook.react.bridge.ReactContextBaseJavaModule
import com.facebook.react.bridge.ReactMethod

/** Android silences an app in the background unless it runs a service like this one. */
class VoiceCallService : Service() {
  override fun onStartCommand(intent: Intent?, flags: Int, startId: Int): Int {
    var types = ServiceInfo.FOREGROUND_SERVICE_TYPE_MEDIA_PLAYBACK
    if (
      Build.VERSION.SDK_INT >= Build.VERSION_CODES.R &&
        checkSelfPermission(Manifest.permission.RECORD_AUDIO) == PackageManager.PERMISSION_GRANTED
    ) {
      types = types or ServiceInfo.FOREGROUND_SERVICE_TYPE_MICROPHONE
    }
    try {
      ServiceCompat.startForeground(this, NOTIFICATION, notification(), types)
    } catch (denied: RuntimeException) {
      // The app may have gone to the background, or lost a permission, since it asked.
      Log.w("VoiceCallService", "Not allowed to keep the call going in the background", denied)
      stopSelf(startId)
    }
    // The call lives in the app: once that is gone there is nothing to restart.
    return START_NOT_STICKY
  }

  override fun onTaskRemoved(intent: Intent?) = stopSelf()

  override fun onBind(intent: Intent?) = null

  private fun notification(): Notification {
    if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.O) {
      val channel =
        NotificationChannel(
          CHANNEL,
          getString(R.string.call_channel),
          NotificationManager.IMPORTANCE_LOW,
        )
      channel.setShowBadge(false)
      getSystemService(NotificationManager::class.java).createNotificationChannel(channel)
    }
    val open = Intent(this, MainActivity::class.java).setFlags(Intent.FLAG_ACTIVITY_SINGLE_TOP)
    return NotificationCompat.Builder(this, CHANNEL)
      .setContentTitle(getString(R.string.app_name))
      .setContentText(getString(R.string.call_running))
      .setSmallIcon(android.R.drawable.ic_btn_speak_now)
      .setContentIntent(PendingIntent.getActivity(this, 0, open, PendingIntent.FLAG_IMMUTABLE))
      .setOngoing(true)
      .build()
  }

  private companion object {
    const val CHANNEL = "mqvi_voice_call"
    const val NOTIFICATION = 1
  }
}

/** Starts and stops that service for JavaScript. */
class VoiceCall(private val context: ReactApplicationContext) :
  ReactContextBaseJavaModule(context) {
  override fun getName() = NAME

  private val service
    get() = Intent(context, VoiceCallService::class.java)

  @ReactMethod
  fun start(promise: Promise) {
    try {
      ContextCompat.startForegroundService(context, service)
      promise.resolve(null)
    } catch (error: RuntimeException) {
      promise.reject("voice_call_service", error)
    }
  }

  @ReactMethod
  fun stop(promise: Promise) {
    context.stopService(service)
    promise.resolve(null)
  }

  companion object {
    const val NAME = "VoiceCallService"
  }
}
