package ai.printmint.jetmic

object NativeBridge {
    fun load() {
        System.loadLibrary("jetmic_android_native")
    }

    external fun start(fileDescriptor: Int)
    external fun stop()
}
