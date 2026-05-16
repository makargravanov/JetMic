package gh.makargravanov

import android.Manifest
import android.app.Activity
import android.app.PendingIntent
import android.content.BroadcastReceiver
import android.content.Context
import android.content.Intent
import android.content.IntentFilter
import android.content.pm.PackageManager
import android.hardware.usb.UsbAccessory
import android.hardware.usb.UsbManager
import android.os.Bundle
import android.util.Log
import android.widget.Button
import android.widget.LinearLayout
import android.widget.TextView

class MainActivity : Activity() {
    private lateinit var status: TextView
    private val usbPermissionReceiver = object : BroadcastReceiver() {
        override fun onReceive(context: Context, intent: Intent) {
            if (intent.action != ACTION_USB_PERMISSION) {
                return
            }

            val accessory = intent.getParcelableExtra(UsbManager.EXTRA_ACCESSORY, UsbAccessory::class.java)
            val granted = intent.getBooleanExtra(UsbManager.EXTRA_PERMISSION_GRANTED, false)
            Log.i(TAG, "USB accessory permission result granted=$granted accessory=$accessory")
            if (granted) {
                status.text = "USB accessory permission granted.\nBuild: $BUILD_MARKER"
                startJetMicService()
            } else {
                status.text = "USB accessory permission denied.\nBuild: $BUILD_MARKER"
            }
        }
    }

    override fun onCreate(savedInstanceState: Bundle?) {
        super.onCreate(savedInstanceState)
        Log.i(TAG, "MainActivity created")
        requestRuntimePermissions()
        registerReceiver(
            usbPermissionReceiver,
            IntentFilter(ACTION_USB_PERMISSION),
            Context.RECEIVER_NOT_EXPORTED,
        )

        status = TextView(this).apply {
            text = "JetMic is ready for USB accessory streaming.\nBuild: $BUILD_MARKER"
            textSize = 18f
        }
        val start = Button(this).apply {
            text = "Start foreground receiver"
            setOnClickListener {
                Log.i(TAG, "Start button clicked")
                requestAccessoryPermissionThenStart()
            }
        }
        val stop = Button(this).apply {
            text = "Stop"
            setOnClickListener {
                Log.i(TAG, "Stop button clicked")
                startService(Intent(this@MainActivity, JetMicService::class.java).apply {
                    action = JetMicService.ACTION_STOP
                })
            }
        }

        setContentView(LinearLayout(this).apply {
            orientation = LinearLayout.VERTICAL
            setPadding(40, 64, 40, 40)
            addView(status)
            addView(start)
            addView(stop)
        })
    }

    override fun onDestroy() {
        unregisterReceiver(usbPermissionReceiver)
        super.onDestroy()
    }

    private fun requestAccessoryPermissionThenStart() {
        val usbManager = getSystemService(Context.USB_SERVICE) as UsbManager
        val accessory = usbManager.accessoryList?.firstOrNull()
        if (accessory == null) {
            Log.e(TAG, "No USB accessory available when Start was pressed")
            status.text = "No USB accessory available. Start desktop receiver first.\nBuild: $BUILD_MARKER"
            return
        }

        Log.i(
            TAG,
            "Start requested for accessory manufacturer=${accessory.manufacturer} model=${accessory.model} version=${accessory.version}"
        )
        if (usbManager.hasPermission(accessory)) {
            Log.i(TAG, "USB accessory permission already granted")
            startJetMicService()
            return
        }

        Log.i(TAG, "Requesting USB accessory permission")
        status.text = "Requesting USB accessory permission...\nBuild: $BUILD_MARKER"
        val permissionIntent = PendingIntent.getBroadcast(
            this,
            0,
            Intent(ACTION_USB_PERMISSION).setPackage(packageName),
            PendingIntent.FLAG_UPDATE_CURRENT or PendingIntent.FLAG_MUTABLE,
        )
        usbManager.requestPermission(accessory, permissionIntent)
    }

    private fun startJetMicService() {
        Log.i(TAG, "Starting JetMicService")
        startForegroundService(Intent(this@MainActivity, JetMicService::class.java).apply {
            action = JetMicService.ACTION_START
        })
    }

    private fun requestRuntimePermissions() {
        val missing = arrayOf(
            Manifest.permission.RECORD_AUDIO,
            Manifest.permission.POST_NOTIFICATIONS,
        ).filter { checkSelfPermission(it) != PackageManager.PERMISSION_GRANTED }

        if (missing.isNotEmpty()) {
            Log.i(TAG, "Requesting permissions: $missing")
            requestPermissions(missing.toTypedArray(), PERMISSION_REQUEST_CODE)
        } else {
            Log.i(TAG, "All runtime permissions already granted")
        }
    }

    override fun onRequestPermissionsResult(
        requestCode: Int,
        permissions: Array<out String>,
        grantResults: IntArray,
    ) {
        super.onRequestPermissionsResult(requestCode, permissions, grantResults)
        Log.i(
            TAG,
            "Permissions result requestCode=$requestCode results=${
                permissions.zip(grantResults.toTypedArray()).joinToString()
            }"
        )
    }

    companion object {
        private const val TAG = "JetMic"
        private const val PERMISSION_REQUEST_CODE = 10
        private const val ACTION_USB_PERMISSION = "gh.makargravanov.USB_PERMISSION"
        private const val BUILD_MARKER = "diagnostics-20260516-2"
    }
}
