package gh.makargravanov

import android.util.Log

object NativeBridge {
    fun load() {
        Log.i(TAG, "Loading libjetmic_android_native")
        System.loadLibrary("jetmic_android_native")
        Log.i(TAG, "Loaded libjetmic_android_native")
    }

    external fun start(fileDescriptor: Int)
    external fun stop()

    private const val TAG = "JetMic"
}
