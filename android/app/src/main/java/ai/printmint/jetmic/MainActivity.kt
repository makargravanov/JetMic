package ai.printmint.jetmic

import android.Manifest
import android.app.Activity
import android.content.Intent
import android.content.pm.PackageManager
import android.os.Bundle
import android.widget.Button
import android.widget.LinearLayout
import android.widget.TextView

class MainActivity : Activity() {
    override fun onCreate(savedInstanceState: Bundle?) {
        super.onCreate(savedInstanceState)
        requestPermissions(arrayOf(Manifest.permission.RECORD_AUDIO, Manifest.permission.POST_NOTIFICATIONS), 10)

        val status = TextView(this).apply {
            text = "JetMic is ready for USB accessory streaming."
            textSize = 18f
        }
        val start = Button(this).apply {
            text = "Start foreground receiver"
            setOnClickListener {
                startForegroundService(Intent(this@MainActivity, JetMicService::class.java).apply {
                    action = JetMicService.ACTION_START
                })
            }
        }
        val stop = Button(this).apply {
            text = "Stop"
            setOnClickListener {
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

        if (checkSelfPermission(Manifest.permission.RECORD_AUDIO) != PackageManager.PERMISSION_GRANTED) {
            requestPermissions(arrayOf(Manifest.permission.RECORD_AUDIO), 11)
        }
    }
}
