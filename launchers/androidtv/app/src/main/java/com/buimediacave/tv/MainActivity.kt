package com.buimediacave.tv

import android.annotation.SuppressLint
import android.app.AlertDialog
import android.content.ComponentName
import android.content.Intent
import android.graphics.Color
import android.net.Uri
import android.os.Bundle
import android.speech.RecognizerIntent
import android.view.KeyEvent
import android.view.View
import android.webkit.JavascriptInterface
import android.webkit.WebResourceError
import android.webkit.WebResourceRequest
import android.webkit.WebSettings
import android.webkit.WebView
import android.webkit.WebViewClient
import android.widget.EditText
import android.widget.Toast
import androidx.activity.result.contract.ActivityResultContracts
import androidx.appcompat.app.AppCompatActivity
import org.json.JSONObject

class MainActivity : AppCompatActivity() {

    private lateinit var webView: WebView
    private var activePlaybackId: String? = null

    private val prefs by lazy { getSharedPreferences("mediacave", MODE_PRIVATE) }

    private val vlcLauncher = registerForActivityResult(
        ActivityResultContracts.StartActivityForResult()
    ) { result ->
        val id = activePlaybackId ?: return@registerForActivityResult
        activePlaybackId = null
        val extras = result.data?.extras
        val posMs = extras?.getLong("extra_position", 0L) ?: 0L
        val durMs = extras?.getLong("extra_duration", 0L) ?: 0L
        val posSec = posMs / 1000.0
        val durSec = durMs / 1000.0
        val ended = durMs > 0 && posMs >= durMs
        val js = "window.onVlcResult && window.onVlcResult(${JSONObject.quote(id)}, $posSec, $durSec, $ended);"
        webView.post { webView.evaluateJavascript(js, null) }
    }

    private val voiceLauncher = registerForActivityResult(
        ActivityResultContracts.StartActivityForResult()
    ) { result ->
        if (result.resultCode != RESULT_OK) return@registerForActivityResult
        val spoken = result.data
            ?.getStringArrayListExtra(RecognizerIntent.EXTRA_RESULTS)
            ?.firstOrNull()
            ?.trim()
            .orEmpty()
        if (spoken.isNotEmpty()) {
            val js = "window.onVoiceResult && window.onVoiceResult(${JSONObject.quote(spoken)});"
            webView.post { webView.evaluateJavascript(js, null) }
        }
    }

    @SuppressLint("SetJavaScriptEnabled")
    override fun onCreate(savedInstanceState: Bundle?) {
        super.onCreate(savedInstanceState)
        window.decorView.systemUiVisibility = (
            View.SYSTEM_UI_FLAG_IMMERSIVE_STICKY
                or View.SYSTEM_UI_FLAG_FULLSCREEN
                or View.SYSTEM_UI_FLAG_HIDE_NAVIGATION
            )

        webView = WebView(this).apply {
            setBackgroundColor(Color.parseColor("#080a0f"))
            settings.javaScriptEnabled = true
            settings.domStorageEnabled = true
            settings.mediaPlaybackRequiresUserGesture = false
            settings.cacheMode = WebSettings.LOAD_DEFAULT
            webViewClient = object : WebViewClient() {
                override fun onReceivedError(
                    view: WebView?,
                    request: WebResourceRequest?,
                    error: WebResourceError?
                ) {
                    if (request?.isForMainFrame == true) {
                        val desc = error?.description?.toString() ?: "Connection error"
                        runOnUiThread { promptServerUrl("Could not connect: $desc") }
                    }
                }
            }
            addJavascriptInterface(JsBridge(), "MediaCaveAndroid")
        }
        setContentView(webView)
        loadServer()
    }

    private fun serverBase(): String =
        prefs.getString("server_url", "http://192.168.8.26:8090")!!
            .trim()
            .trimEnd('/')

    private fun loadServer() {
        webView.loadUrl("${serverBase()}/tv?platform=androidtv")
    }

    private fun promptServerUrl(errorMessage: String? = null) {
        val input = EditText(this).apply {
            setText(serverBase())
            setSingleLine()
        }
        AlertDialog.Builder(this)
            .setTitle("Bui's Media Cave Server")
            .setMessage(errorMessage ?: "Enter your NAS URL (for example http://192.168.8.26:8090)")
            .setView(input)
            .setPositiveButton("Connect") { _, _ ->
                val url = input.text.toString().trim().trimEnd('/')
                if (url.startsWith("http://") || url.startsWith("https://")) {
                    prefs.edit().putString("server_url", url).apply()
                    loadServer()
                }
            }
            .setNegativeButton("Cancel", null)
            .show()
    }

    override fun dispatchKeyEvent(event: KeyEvent): Boolean {
        if (event.keyCode == KeyEvent.KEYCODE_MENU && event.action == KeyEvent.ACTION_UP) {
            promptServerUrl()
            return true
        }
        if (event.keyCode == KeyEvent.KEYCODE_BACK) {
            if (event.action == KeyEvent.ACTION_UP) {
                webView.evaluateJavascript("window.handleNativeBack && window.handleNativeBack();") { res ->
                    if (res != "true") finish()
                }
            }
            return true
        }
        return super.dispatchKeyEvent(event)
    }

    inner class JsBridge {
        @JavascriptInterface
        fun isShield(): Boolean = true

        @JavascriptInterface
        fun openServerSettings() {
            runOnUiThread { promptServerUrl() }
        }

        @JavascriptInterface
        fun playInVlc(
            url: String,
            title: String,
            positionMs: Long,
            subtitlePath: String,
            movieId: String
        ) {
            runOnUiThread {
                activePlaybackId = movieId
                val intent = Intent(Intent.ACTION_VIEW).apply {
                    setDataAndType(Uri.parse(url), "video/*")
                    component = ComponentName(
                        "org.videolan.vlc",
                        "org.videolan.vlc.gui.video.VideoPlayerActivity"
                    )
                    putExtra("title", title)
                    putExtra("position", positionMs.coerceAtLeast(0L).toInt())
                    putExtra("from_start", positionMs <= 0L)
                    putExtra("return_result", true)
                    if (subtitlePath.isNotEmpty()) {
                        putExtra("subtitles_location", subtitlePath)
                    }
                }
                try {
                    vlcLauncher.launch(intent)
                } catch (_: Exception) {
                    activePlaybackId = null
                    Toast.makeText(
                        this@MainActivity,
                        "Install VLC from Google Play on Shield.",
                        Toast.LENGTH_LONG
                    ).show()
                }
            }
        }

        @JavascriptInterface
        fun startVoiceSearch() {
            runOnUiThread {
                val intent = Intent(RecognizerIntent.ACTION_RECOGNIZE_SPEECH).apply {
                    putExtra(
                        RecognizerIntent.EXTRA_LANGUAGE_MODEL,
                        RecognizerIntent.LANGUAGE_MODEL_FREE_FORM
                    )
                    putExtra(RecognizerIntent.EXTRA_PROMPT, "Ask Bui's Media Cave…")
                }
                try {
                    voiceLauncher.launch(intent)
                } catch (_: Exception) {
                    Toast.makeText(
                        this@MainActivity,
                        "Voice search is unavailable on this device.",
                        Toast.LENGTH_SHORT
                    ).show()
                }
            }
        }
    }
}
