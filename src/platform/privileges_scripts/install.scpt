on run {agent_file}

  set app_exe to "/Applications/HopToDesk.app/Contents/MacOS/hoptodesk"

  set sh1 to "echo " & quoted form of agent_file & " > /Library/LaunchAgents/com.hoptodesk.HopToDesk_server.plist && chown root:wheel /Library/LaunchAgents/com.hoptodesk.HopToDesk_server.plist;"

  set sh2 to "HOME=/var/root " & quoted form of app_exe & " --shared-mac after-install </dev/null >/dev/null 2>&1; if [ $? -eq 3 ]; then launchctl bootout system/com.hoptodesk.HopToDesk_service 2>/dev/null; /bin/rm -f /Library/LaunchDaemons/com.hoptodesk.HopToDesk_service.plist /tmp/hoptodesk_service.err /tmp/hoptodesk_service.out; fi; true"

  set sh to sh1 & sh2

  do shell script sh with prompt "HopToDesk wants to install the service" with administrator privileges
end run
