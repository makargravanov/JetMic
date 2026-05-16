package gh.makargravanov

import android.app.Notification
import android.app.NotificationChannel
import android.app.NotificationManager
import android.app.Service
import android.content.Context
import android.content.Intent
import android.hardware.usb.UsbAccessory
import android.hardware.usb.UsbManager
import android.os.IBinder
import android.util.Log

class JetMicService : Service() {
    override fun onCreate() {
        super.onCreate()
        Log.i(TAG, "Service created; loading native library")
        NativeBridge.load()
        createChannel()
    }

    override fun onStartCommand(intent: Intent?, flags: Int, startId: Int): Int {
        Log.i(TAG, "Service command: ${intent?.action}")
        when (intent?.action) {
            ACTION_STOP -> {
                Thread {
                    Log.i(TAG, "Stopping native stream")
                    try {
                        NativeBridge.stop()
                        Log.i(TAG, "Native stream stopped")
                    } catch (error: Throwable) {
                        Log.e(TAG, "Native stop failed", error)
                    } finally {
                        stopForeground(STOP_FOREGROUND_REMOVE)
                        stopSelf()
                    }
                }.start()
            }
            else -> {
                Log.i(TAG, "Starting foreground notification")
                startForeground(NOTIFICATION_ID, notification())
                openAccessoryAndStart()
            }
        }
        return START_NOT_STICKY
    }

    override fun onBind(intent: Intent?): IBinder? = null

    private fun openAccessoryAndStart() {
        val usbManager = getSystemService(Context.USB_SERVICE) as UsbManager
        val accessories = usbManager.accessoryList
        Log.i(TAG, "Accessory list size=${accessories?.size ?: 0}")
        if (accessories.isNullOrEmpty()) {
            Log.e(TAG, "No USB accessory available; desktop has not switched the phone into AOA")
            return
        }

        val accessory: UsbAccessory = accessories.first()
        Log.i(
            TAG,
            "Opening accessory manufacturer=${accessory.manufacturer} model=${accessory.model} version=${accessory.version}"
        )
        if (!usbManager.hasPermission(accessory)) {
            Log.e(TAG, "No permission for USB accessory; MainActivity must request permission before starting service")
            stopSelf()
            return
        }

        val descriptor = try {
            usbManager.openAccessory(accessory)
        } catch (error: SecurityException) {
            Log.e(TAG, "openAccessory failed because permission was not granted", error)
            stopSelf()
            return
        }
        if (descriptor == null) {
            Log.e(TAG, "openAccessory returned null; USB accessory permission may be missing")
            stopSelf()
            return
        }

        Log.i(TAG, "Starting native stream with detached accessory fd")
        try {
            val fd = descriptor.detachFd()
            Log.i(TAG, "Detached accessory fd=$fd")
            NativeBridge.start(fd)
            Log.i(TAG, "Native stream start returned")
        } catch (error: Throwable) {
            Log.e(TAG, "Native start failed", error)
        }
    }

    private fun createChannel() {
        Log.i(TAG, "Creating notification channel")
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
        const val ACTION_START = "gh.makargravanov.START"
        const val ACTION_STOP = "gh.makargravanov.STOP"
        private const val TAG = "JetMic"
        private const val CHANNEL_ID = "jetmic_stream"
        private const val NOTIFICATION_ID = 1
    }
}
