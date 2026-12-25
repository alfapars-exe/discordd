package net.mqvi.app

import android.os.Handler
import android.os.Looper
import android.speech.tts.TextToSpeech
import com.facebook.react.bridge.ReactApplicationContext
import java.util.Locale
import net.mqvi.app.spec.NativeSpeechSpec

/** Reads text aloud with the phone's own voice. Everything runs on the main thread. */
class Speech(private val context: ReactApplicationContext) : NativeSpeechSpec(context) {
  private class Line(val text: String, val language: String, val rate: Float)

  private val main = Handler(Looper.getMainLooper())
  private val waiting = ArrayList<Line>()
  private var engine: TextToSpeech? = null
  private var ready = false

  override fun speak(text: String, language: String, rate: Double) {
    main.post {
      waiting += Line(text, language, rate.toFloat())
      if (ready) flush()
      // The listener may run before the constructor returns, so it only posts.
      else if (engine == null) engine = TextToSpeech(context) { main.post { started(it) } }
    }
  }

  override fun stop() {
    main.post {
      waiting.clear()
      engine?.stop()
    }
  }

  override fun invalidate() {
    main.post { close() }
    super.invalidate()
  }

  private fun started(status: Int) {
    if (engine == null) return
    ready = status == TextToSpeech.SUCCESS
    if (ready) flush() else close()
  }

  private fun flush() {
    val voice = engine ?: return
    for (line in waiting) {
      // A language the phone lacks leaves the voice as it was.
      voice.setLanguage(Locale.forLanguageTag(line.language))
      voice.setSpeechRate(line.rate)
      val text = line.text.take(TextToSpeech.getMaxSpeechInputLength())
      voice.speak(text, TextToSpeech.QUEUE_ADD, null, null)
    }
    waiting.clear()
  }

  private fun close() {
    waiting.clear()
    engine?.shutdown()
    engine = null
    ready = false
  }
}
