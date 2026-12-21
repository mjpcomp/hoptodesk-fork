set app_exe to "/Applications/HopToDesk.app/Contents/MacOS/hoptodesk"
set sh1 to "HOME=/var/root " & quoted form of app_exe & " --shared-mac after-uninstall </dev/null >/dev/null 2>&1;"
set sh2 to "launchctl bootout system/com.hoptodesk.HopToDesk_service 2>/dev/null;"
set sh3 to "/bin/rm -f /Library/LaunchDaemons/com.hoptodesk.HopToDesk_service.plist;"
set sh4 to "/bin/rm -f /Library/LaunchAgents/com.hoptodesk.HopToDesk_server.plist;"
set sh5 to "launchctl bootout system/com.hoptodesk.HopToDesk_watch 2>/dev/null; /bin/rm -f /Library/LaunchDaemons/com.hoptodesk.HopToDesk_watch.plist;"

set sh to sh1 & sh2 & sh3 & sh4 & sh5
do shell script sh with prompt "HopToDesk wants to remove the service" with administrator privileges
