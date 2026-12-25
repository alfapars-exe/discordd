package net.mqvi.app

import ai.onnxruntime.OnnxJavaType
import ai.onnxruntime.OnnxTensor
import ai.onnxruntime.OrtEnvironment
import ai.onnxruntime.OrtSession
import android.graphics.Bitmap
import android.graphics.BitmapFactory
import android.graphics.ColorSpace
import android.graphics.Matrix
import android.media.ExifInterface
import android.media.MediaMetadataRetriever
import android.os.Build
import android.os.SystemClock
import com.facebook.animated.gif.GifImage
import com.facebook.animated.webp.WebPImage
import com.facebook.common.references.CloseableReference
import com.facebook.drawee.backends.pipeline.Fresco
import com.facebook.imagepipeline.animated.base.AnimatedImage
import com.facebook.imagepipeline.animated.base.AnimatedImageFrame
import com.facebook.imagepipeline.animated.base.AnimatedImageResult
import com.facebook.imagepipeline.animated.impl.AnimatedDrawableBackendImpl
import com.facebook.imagepipeline.animated.impl.AnimatedImageCompositor
import com.facebook.imagepipeline.animated.util.AnimatedDrawableUtil
import com.facebook.react.bridge.Arguments
import com.facebook.react.bridge.Promise
import com.facebook.react.bridge.ReactApplicationContext
import com.facebook.react.bridge.WritableMap
import java.io.File
import java.nio.ByteBuffer
import java.nio.ByteOrder
import java.util.concurrent.Executors
import java.util.concurrent.ScheduledFuture
import java.util.concurrent.TimeUnit
import kotlin.math.roundToLong
import net.mqvi.app.spec.NativeClassifierSpec

/** Runs the web's two picture models on the phone, one picture at a time. */
class Classifier(private val context: ReactApplicationContext) : NativeClassifierSpec(context) {
  private class Models(val first: OrtSession, val second: OrtSession?)

  // Everything below runs on this one thread.
  private val thread = Executors.newSingleThreadScheduledExecutor()
  private val environment by lazy { OrtEnvironment.getEnvironment() }
  private var models: Models? = null
  private var closing: ScheduledFuture<*>? = null

  override fun classify(path: String, promise: Promise) =
    answer(promise) { look(decode(File(path))) }

  override fun classifyFrame(
    path: String,
    index: Double,
    frameCount: Double,
    width: Double,
    height: Double,
    promise: Promise,
  ) =
    answer(promise) {
      val image = animation(File(path))
      val picture =
        try {
          require(image.frameCount == frameCount.toInt())
          require(image.width == width.toInt() && image.height == height.toInt())
          require(image.width.toLong() * image.height <= MOST_PIXELS)
          frame(image, index.toInt())
        } finally {
          image.dispose()
        }
      look(picture)
    }

  /** The decoders that also show animations in the app. */
  private fun animation(file: File): AnimatedImage {
    require(file.length() <= MOST_BYTES && Fresco.hasBeenInitialized())
    val bytes = file.readBytes()
    return if (bytes.size > 4 && String(bytes, 0, 4, Charsets.US_ASCII) == "RIFF") {
      WebPImage.createFromByteArray(bytes, null)
    } else {
      GifImage.createFromByteArray(bytes)
    }
  }

  /** A frame with what earlier ones leave of it. */
  private fun frame(image: AnimatedImage, index: Int): Bitmap {
    if (image is GifImage) requireDecoded(image, index)
    val end = SystemClock.elapsedRealtime() + MOST_TIME
    val steps =
      object : AnimatedImageCompositor.Callback {
        override fun onIntermediateResult(frameNumber: Int, bitmap: Bitmap) =
          check(SystemClock.elapsedRealtime() < end)

        override fun getCachedBitmap(frameNumber: Int): CloseableReference<Bitmap>? = null
      }
    val all = AnimatedImageResult.forAnimatedImage(image)
    val frames = AnimatedDrawableBackendImpl(AnimatedDrawableUtil(), all, null, false)
    val picture = Bitmap.createBitmap(image.width, image.height, Bitmap.Config.ARGB_8888)
    try {
      AnimatedImageCompositor(frames, false, steps).renderFrame(index, picture)
      return picture
    } catch (error: Throwable) {
      picture.recycle()
      throw error
    } finally {
      frames.dropCaches()
    }
  }

  /** The GIF decoder is silent about a broken frame, but then it draws nothing at all. */
  private fun requireDecoded(image: GifImage, index: Int) {
    val frame: AnimatedImageFrame = image.getFrame(index)
    try {
      val alone = Bitmap.createBitmap(frame.width, frame.height, Bitmap.Config.ARGB_8888)
      try {
        frame.renderFrame(alone.width, alone.height, alone)
        val row = IntArray(alone.width)
        require(
          (0 until alone.height).any { y ->
            alone.getPixels(row, 0, alone.width, 0, y, alone.width, 1)
            row.any { it != 0 }
          }
        )
      } finally {
        alone.recycle()
      }
    } finally {
      frame.dispose()
    }
  }

  override fun videoInfo(path: String, promise: Promise) =
    answer(promise) {
      video(path) { video ->
        fun known(key: Int) = requireNotNull(video.extractMetadata(key)).toDouble()
        val width = known(MediaMetadataRetriever.METADATA_KEY_VIDEO_WIDTH)
        val height = known(MediaMetadataRetriever.METADATA_KEY_VIDEO_HEIGHT)
        val turn = video.extractMetadata(MediaMetadataRetriever.METADATA_KEY_VIDEO_ROTATION)
        val sideways = turn == "90" || turn == "270"
        Arguments.createMap().apply {
          putDouble("duration", known(MediaMetadataRetriever.METADATA_KEY_DURATION) / 1000)
          putDouble("width", if (sideways) height else width)
          putDouble("height", if (sideways) width else height)
        }
      }
    }

  override fun classifyVideoFrame(
    path: String,
    seconds: Double,
    width: Double,
    height: Double,
    promise: Promise,
  ) =
    answer(promise) {
      val time = (seconds * 1_000_000).roundToLong()
      val picture =
        video(path) {
          requireNotNull(it.getFrameAtTime(time, MediaMetadataRetriever.OPTION_CLOSEST))
        }
      look(picture) { it.width == width.toInt() && it.height == height.toInt() }
    }

  private fun <T> video(path: String, use: (MediaMetadataRetriever) -> T): T {
    val video = MediaMetadataRetriever()
    try {
      video.setDataSource(path)
      return use(video)
    } finally {
      runCatching { video.release() }
    }
  }

  /** What the models say of a picture, which is of no more use then. */
  private fun look(picture: Bitmap, expected: (Bitmap) -> Boolean = { true }): WritableMap {
    val (sexual, disturbing) =
      try {
        require(expected(picture))
        run(picture)
      } finally {
        picture.recycle()
      }
    return Arguments.createMap().apply {
      putDouble("sexual", sexual.toDouble())
      putArray(
        "disturbing",
        Arguments.createArray().apply { disturbing.forEach { pushDouble(it.toDouble()) } },
      )
    }
  }

  private fun answer(promise: Promise, work: () -> WritableMap) {
    thread.execute {
      closing?.cancel(false)
      try {
        promise.resolve(work())
      } catch (error: Throwable) {
        // Also too little memory: the picture then stays hidden.
        promise.reject("E_PICTURE", "The picture cannot be classified")
      }
      closing = thread.schedule(::close, 10, TimeUnit.SECONDS)
    }
  }

  override fun invalidate() {
    thread.execute(::close)
    thread.shutdown()
    super.invalidate()
  }

  private fun close() {
    models?.first?.close()
    models?.second?.close()
    models = null
  }

  private fun load(name: String): OrtSession =
    environment.createSession(context.assets.open("classifier/$name").use { it.readBytes() })

  private fun run(picture: Bitmap): Pair<Float, FloatArray> {
    val loaded =
      models
        ?: Models(load("sexual.onnx"), runCatching { load("disturbing.onnx") }.getOrNull())
          .also { models = it }
    val shape = longArrayOf(picture.height.toLong(), picture.width.toLong(), 4)
    return OnnxTensor.createTensor(environment, pixels(picture), shape, OnnxJavaType.UINT8).use {
      input ->
      loaded.first.run(mapOf("pixels" to input)).use { answer ->
        val sexual = (answer.get("sexual").get() as OnnxTensor).floatBuffer.get(0)
        val image = answer.get("image").get() as OnnxTensor
        sexual to runCatching { disturbing(loaded.second!!, image) }.getOrDefault(FloatArray(0))
      }
    }
  }

  private fun disturbing(model: OrtSession, image: OnnxTensor): FloatArray =
    model.run(mapOf("image" to image)).use { answer ->
      val values = (answer.get("probabilities").get() as OnnxTensor).floatBuffer
      FloatArray(values.remaining()).also { values.get(it) }
    }

  /** Red, green, blue, alpha; getPixels takes the alpha out of the colours, as a canvas does. */
  private fun pixels(picture: Bitmap): ByteBuffer {
    val buffer = ByteBuffer.allocateDirect(picture.width * picture.height * 4)
    val row = IntArray(picture.width)
    for (y in 0 until picture.height) {
      picture.getPixels(row, 0, picture.width, 0, y, picture.width, 1)
      for (pixel in row) buffer.putInt((pixel shl 8) or (pixel ushr 24))
    }
    buffer.rewind()
    return buffer.order(ByteOrder.nativeOrder())
  }

  private fun decode(file: File): Bitmap {
    require(file.length() <= MOST_BYTES)
    val options = BitmapFactory.Options().apply { inJustDecodeBounds = true }
    BitmapFactory.decodeFile(file.path, options)
    val size = options.outWidth.toLong() * options.outHeight
    require(options.outWidth > 0 && options.outHeight > 0 && size <= MOST_PIXELS)
    options.inJustDecodeBounds = false
    options.inPreferredConfig = Bitmap.Config.ARGB_8888
    if (Build.VERSION.SDK_INT >= 26) {
      options.inPreferredColorSpace = ColorSpace.get(ColorSpace.Named.SRGB)
    }
    val picture = requireNotNull(BitmapFactory.decodeFile(file.path, options))
    val turn = turnOf(file)
    if (turn.isIdentity) return picture
    return Bitmap.createBitmap(picture, 0, 0, picture.width, picture.height, turn, false).also {
      if (it !== picture) picture.recycle()
    }
  }

  /** Browsers turn a photo as its camera noted. */
  private fun turnOf(file: File) =
    Matrix().apply {
      val noted =
        // Older phones cannot read the note of every format.
        runCatching { ExifInterface(file.path).getAttributeInt(ExifInterface.TAG_ORIENTATION, 1) }
          .getOrDefault(1)
      when (noted) {
        ExifInterface.ORIENTATION_FLIP_HORIZONTAL -> setScale(-1f, 1f)
        ExifInterface.ORIENTATION_ROTATE_180 -> setRotate(180f)
        ExifInterface.ORIENTATION_FLIP_VERTICAL -> setScale(1f, -1f)
        ExifInterface.ORIENTATION_TRANSPOSE -> {
          setRotate(90f)
          postScale(-1f, 1f)
        }
        ExifInterface.ORIENTATION_ROTATE_90 -> setRotate(90f)
        ExifInterface.ORIENTATION_TRANSVERSE -> {
          setRotate(-90f)
          postScale(-1f, 1f)
        }
        ExifInterface.ORIENTATION_ROTATE_270 -> setRotate(270f)
      }
    }

  private companion object {
    const val MOST_BYTES = 12 * 1024 * 1024
    const val MOST_PIXELS = 4_000_000
    /** In milliseconds; nobody waits for a frame any longer. */
    const val MOST_TIME = 30_000L
  }
}
