#!/bin/sh
# Builds the TEST fixture app for the simulator, no signing needed.
set -e; cd "$(dirname "$0")"; rm -rf ClockTest.app; mkdir ClockTest.app
xcrun --sdk iphonesimulator swiftc -parse-as-library -O -target arm64-apple-ios17.0-simulator ClockTest.swift -o ClockTest.app/ClockTest
cat > ClockTest.app/Info.plist <<'P'
<?xml version="1.0" encoding="UTF-8"?><plist version="1.0"><dict><key>CFBundleIdentifier</key><string>test.pilot.ClockTest</string><key>CFBundleExecutable</key><string>ClockTest</string><key>CFBundleName</key><string>ClockTest</string><key>CFBundleVersion</key><string>1</string><key>CFBundleShortVersionString</key><string>1</string><key>CFBundlePackageType</key><string>APPL</string><key>UILaunchScreen</key><dict/><key>UIApplicationSceneManifest</key><dict><key>UISceneConfigurations</key><dict><key>UIWindowSceneSessionRoleApplication</key><array><dict><key>UISceneConfigurationName</key><string>Default</string><key>UISceneDelegateClassName</key><string>ClockTest.SceneDelegate</string></dict></array></dict></dict></dict></plist>
P
