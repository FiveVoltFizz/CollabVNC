package com.collabvnc.app

import android.content.Context
import android.graphics.Color
import android.net.wifi.WifiManager
import android.os.Bundle
import android.view.View
import android.webkit.JavascriptInterface
import android.webkit.WebSettings
import android.webkit.WebView
import androidx.activity.SystemBarStyle
import androidx.activity.enableEdgeToEdge
import androidx.core.view.ViewCompat
import androidx.core.view.WindowInsetsCompat
import androidx.core.view.WindowInsetsControllerCompat

class MainActivity : TauriActivity() {
  // Servers announce themselves over multicast DNS, which most phones drop
  // unless an app holds this lock. Held only while the app is on screen.
  private var multicast: WifiManager.MulticastLock? = null

  override fun onCreate(savedInstanceState: Bundle?) {
    // Light status and navigation icons whatever the system theme: the app
    // is always dark.
    enableEdgeToEdge(
      SystemBarStyle.dark(Color.TRANSPARENT),
      SystemBarStyle.dark(Color.TRANSPARENT),
    )
    super.onCreate(savedInstanceState)
    // The page sits between the status bar and the navigation bar (or the
    // keyboard, when it's open), so the keyboard resizes the page instead of
    // sliding it up, and nothing draws under the bars. The bars show the
    // window's background, the app's own dark.
    ViewCompat.setOnApplyWindowInsetsListener(findViewById<View>(android.R.id.content)) { v, insets ->
      val bars = insets.getInsets(WindowInsetsCompat.Type.systemBars() or WindowInsetsCompat.Type.displayCutout())
      val ime = insets.getInsets(WindowInsetsCompat.Type.ime())
      v.setPadding(bars.left, bars.top, bars.right, maxOf(bars.bottom, ime.bottom))
      WindowInsetsCompat.CONSUMED
    }
    val wifi = applicationContext.getSystemService(Context.WIFI_SERVICE) as WifiManager
    multicast = wifi.createMulticastLock("collabvnc-discovery").apply { setReferenceCounted(false) }
  }

  override fun onWebViewCreate(webView: WebView) {
    super.onWebViewCreate(webView)
    // The page is served as https://, and servers send H.264 over ws://, which
    // a web view otherwise blocks as mixed content (leaving only the much
    // slower picture path).
    webView.settings.mixedContentMode = WebSettings.MIXED_CONTENT_ALWAYS_ALLOW
    webView.addJavascriptInterface(Bridge(this), "CollabVNCAndroid")
  }

  override fun onResume() {
    super.onResume()
    multicast?.acquire()
  }

  override fun onPause() {
    multicast?.release()
    super.onPause()
  }

  override fun onDestroy() {
    if (isFinishing) SessionService.update(applicationContext, 0, "")
    super.onDestroy()
  }

  // Full screen: the status and navigation bars go, and a swipe from the edge
  // shows them for a moment. The insets listener gives the page their room.
  private fun setFullscreen(on: Boolean) {
    val bars = WindowInsetsControllerCompat(window, window.decorView)
    bars.systemBarsBehavior = WindowInsetsControllerCompat.BEHAVIOR_SHOW_TRANSIENT_BARS_BY_SWIPE
    if (on) bars.hide(WindowInsetsCompat.Type.systemBars())
    else bars.show(WindowInsetsCompat.Type.systemBars())
  }

  // Called from dist/phone.js and dist/app.js. The page is the app's own, bundled frontend.
  class Bridge(private val activity: MainActivity) {
    // How many desktops are connected, and their names: while any are, a
    // foreground service keeps the app running when it's out of sight.
    @JavascriptInterface
    fun sessions(count: Int, names: String) {
      SessionService.update(activity.applicationContext, count, names)
    }

    @JavascriptInterface
    fun fullscreen(on: Boolean) {
      activity.runOnUiThread { activity.setFullscreen(on) }
    }
  }
}
