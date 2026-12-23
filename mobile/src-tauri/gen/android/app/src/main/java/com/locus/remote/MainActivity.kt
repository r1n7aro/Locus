package com.locus.remote

import android.os.Bundle
import androidx.activity.enableEdgeToEdge
import androidx.activity.result.contract.ActivityResultContracts

class MainActivity : TauriActivity() {
  val taskAlerts by lazy { TaskAlerts(this) }
  val requestAlerts = registerForActivityResult(ActivityResultContracts.RequestPermission()) {
    taskAlerts.permissionResult(it)
  }

  override fun onCreate(savedInstanceState: Bundle?) {
    enableEdgeToEdge()
    super.onCreate(savedInstanceState)
  }

  override fun onResume() {
    super.onResume()
    taskAlerts.foreground(true)
  }

  override fun onPause() {
    taskAlerts.foreground(false)
    super.onPause()
  }

  override fun onDestroy() {
    taskAlerts.destroy()
    super.onDestroy()
  }
}
