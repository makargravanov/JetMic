package ai.printmint.jetmic

import android.app.Notification
import android.app.NotificationChannel
import android.app.NotificationManager
import android.app.Service
import android.content.Context
import android.content.Intent
import android.hardware.usb.UsbAccessory
import android.hardware.usb.UsbManager
import android.os.IBinder

class JetMicService : Service() {
    override fun onCreate() {
        super.onCreate()
        NativeBridge.load()
        createChannel()
    }

    override fun onStartCommand(intent: Intent?, flags: Int, startId: Int): Int {
        when (intent?.action) {
            ACTION_STOP -> {
                NativeBridge.stop()
                stopForeground(STOP_FOREGROUND_REMOVE)
                stopSelf()
            }
            else -> {
                startForeground(NOTIFICATION_ID, notification())
                openAccessoryAndStart()
            }
        }
        return START_NOT_STICKY
    }

    override fun onBind(intent: Intent?): IBinder? = null

    private fun openAccessoryAndStart() {
        val usbManager = getSystemService(Context.USB_SERVICE) as UsbManager
        val accessory: UsbAccessory = usbManager.accessoryList?.firstOrNull() ?: return
        val descriptor = usbManager.openAccessory(accessory) ?: return
        NativeBridge.start(descriptor.detachFd())
    }

    private fun createChannel() {
        val manager = getSystemService(NotificationManager::class.java)
        manager.createNotificationChannel(
            NotificationChannel(CHANNEL_ID, "JetMic streaming", NotificationManager.IMPORTANCE_LOW)
        )
    }

    private fun notification(): Notification =
        Notification.Builder(this, CHANNEL_ID)
            .setContentTitle("JetMic")
            .setContentText("Streaming microphone audio over USB")
            .setSmallIcon(android.R.drawable.presence_audio_online)
            .setOngoing(true)
            .build()

    companion object {
        const val ACTION_START = "ai.printmint.jetmic.START"
        const val ACTION_STOP = "ai.printmint.jetmic.STOP"
        private const val CHANNEL_ID = "jetmic_stream"
        private const val NOTIFICATION_ID = 1
    }
}
