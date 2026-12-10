import 'dart:async';
import 'dart:convert';

import 'package:flutter/material.dart';
import 'package:flutter_hbb/common/formatter/id_formatter.dart';
import 'package:flutter_hbb/common/widgets/peers_view.dart';
import 'package:flutter_hbb/consts.dart';
import 'package:get/get.dart';
import 'package:url_launcher/url_launcher.dart';

import '../../common.dart';
import '../../models/platform_model.dart';

final dashboardDevicesLoading = false.obs;
final dashboardDevicesChanged = 0.obs;

const _wolAlreadyOnline = 'wol_already_online_tip';
const _wolSignIn = 'wol_sign_in_tip';

class DashboardDevice {
  final String id;
  final String name;
  final String computerName;
  final String group;
  final String os;
  final bool online;

  DashboardDevice.fromJson(Map<String, dynamic> json)
      : id = '${json['id'] ?? ''}',
        name = '${json['name'] ?? ''}',
        computerName = '${json['computer_name'] ?? ''}',
        group = '${json['group'] ?? ''}',
        os = '${json['os'] ?? ''}',
        online = json['online'] == true;

  String get title => name.isNotEmpty
      ? name
      : computerName.isNotEmpty
          ? computerName
          : formatID(id);

  String get platform {
    final lower = os.toLowerCase();
    if (lower.startsWith('mac') || lower.startsWith('darwin')) {
      return kPeerPlatformMacOS;
    }
    if (lower.startsWith('linux')) return kPeerPlatformLinux;
    if (lower.startsWith('android')) return kPeerPlatformAndroid;
    if (lower.startsWith('ios')) return kPeerPlatformiOS;
    return kPeerPlatformWindows;
  }

  bool matches(String search) {
    if (search.isEmpty) return true;
    final label = (name.isNotEmpty ? name : computerName).toLowerCase();
    return label.contains(search) || id.contains(search.replaceAll(' ', ''));
  }
}

class DashboardDevicesSnapshot {
  final bool signedIn;
  final bool pending;
  final bool busy;
  final bool loaded;
  final String error;
  final String email;
  final List<DashboardDevice> devices;

  DashboardDevicesSnapshot(Map<String, dynamic> json)
      : signedIn = json['signed_in'] == true,
        pending = json['pending'] == true,
        busy = json['busy'] == true,
        loaded = json['loaded'] == true,
        error = '${json['error'] ?? ''}',
        email = '${json['email'] ?? ''}',
        devices = (json['devices'] is List ? json['devices'] as List : [])
            .whereType<Map<String, dynamic>>()
            .map(DashboardDevice.fromJson)
            .toList();

  static DashboardDevicesSnapshot read() {
    try {
      return DashboardDevicesSnapshot(
          jsonDecode(bind.mainDashboardDevicesState()) as Map<String, dynamic>);
    } catch (e) {
      debugPrint('Dashboard devices: bad state: $e');
      return DashboardDevicesSnapshot({});
    }
  }
}

Future<void> refreshDashboardDevices() async {
  await bind.mainDashboardDevicesClearError();
  await bind.mainDashboardDevicesRefresh();
  dashboardDevicesChanged.value++;
}

bool finishDashboardSignIn(Uri uri) {
  if (!bind.mainDashboardDevicesFinishSignIn(query: uri.query)) return false;
  dashboardDevicesChanged.value++;
  return true;
}

class DashboardDevicesView extends StatefulWidget {
  final void Function() onSignedOut;
  const DashboardDevicesView({Key? key, required this.onSignedOut})
      : super(key: key);

  @override
  State<DashboardDevicesView> createState() => _DashboardDevicesViewState();
}

class _DashboardDevicesViewState extends State<DashboardDevicesView>
    with WidgetsBindingObserver {
  var _snapshot = DashboardDevicesSnapshot.read();
  Timer? _watch;
  Worker? _answerWorker;
  bool _starting = false;
  bool _loading = false;
  bool _connecting = false;
  final Set<String> _collapsed = {};

  @override
  void initState() {
    super.initState();
    WidgetsBinding.instance.addObserver(this);
    _answerWorker = ever(dashboardDevicesChanged, (_) => _update());
    _update();
  }

  @override
  void dispose() {
    WidgetsBinding.instance.removeObserver(this);
    _answerWorker?.dispose();
    _watch?.cancel();
    super.dispose();
  }

  @override
  void didChangeAppLifecycleState(AppLifecycleState state) {
    if (state == AppLifecycleState.resumed) _update();
  }

  void _update() {
    if (!mounted) return;
    final snapshot = DashboardDevicesSnapshot.read();
    setState(() => _snapshot = snapshot);
    dashboardDevicesLoading.value = snapshot.busy;
    if (snapshot.signedIn &&
        !snapshot.loaded &&
        !snapshot.busy &&
        snapshot.error.isEmpty &&
        !_loading) {
      _load();
    } else if (snapshot.busy) {
      _startWatch();
    }
  }

  Future<void> _load() async {
    _loading = true;
    await bind.mainDashboardDevicesRefresh();
    _loading = false;
    _update();
  }

  void _startWatch() {
    if (_watch != null) return;
    _watch = Timer.periodic(const Duration(milliseconds: 500), (timer) {
      final snapshot = DashboardDevicesSnapshot.read();
      if (!mounted) {
        timer.cancel();
        _watch = null;
        return;
      }
      setState(() => _snapshot = snapshot);
      dashboardDevicesLoading.value = snapshot.busy;
      if (!snapshot.busy) {
        timer.cancel();
        _watch = null;
        _update();
      }
    });
  }

  Future<void> _signIn() async {
    setState(() => _starting = true);
    await bind.mainDashboardDevicesClearError();
    final url = await bind.mainDashboardDevicesSignIn();
    if (!mounted) return;
    setState(() => _starting = false);
    _update();
    if (url.isNotEmpty) {
      await launchUrl(Uri.parse(url), mode: LaunchMode.externalApplication);
    }
  }

  Future<void> _cancel() async {
    await bind.mainDashboardDevicesCancelSignIn();
    _update();
  }

  Future<void> _signOut() async {
    await bind.mainDashboardDevicesSignOut();
    _update();
    widget.onSignedOut();
  }

  Future<void> _pullToRefresh() async {
    await refreshDashboardDevices();
    for (var i = 0; i < 60 && DashboardDevicesSnapshot.read().busy; i++) {
      await Future.delayed(const Duration(milliseconds: 500));
    }
  }

  Future<void> _open(DashboardDevice device) async {
    if (_connecting || _snapshot.busy) return;
    setState(() => _connecting = true);
    try {
      if (!device.online) {
        final tip = await bind.mainDashboardDevicesWake(id: device.id);
        if (tip != _wolAlreadyOnline) {
          _update();
          if (tip != _wolSignIn && mounted) _showWakeResult(tip);
          return;
        }
      }
      final reply = jsonDecode(
          await bind.mainDashboardDevicesConnect(id: device.id)) as Map;
      _update();
      if (reply['id'] == null || !mounted) return;
      final password = '${reply['password'] ?? ''}';
      final token = '${reply['token'] ?? ''}';
      connect(context, device.id,
          password: password.isEmpty ? null : password,
          tokenex: token.isEmpty ? null : token);
    } finally {
      if (mounted) setState(() => _connecting = false);
    }
  }

  void _showWakeResult(String tip) {
    showDialog(
      context: context,
      builder: (context) => AlertDialog(
        title: Text(translate('WOL')),
        content: Text(translate(tip)),
        actions: [
          TextButton(
            onPressed: () => Navigator.pop(context),
            child: Text(translate('OK')),
          ),
        ],
      ),
    );
  }

  @override
  Widget build(BuildContext context) {
    final error = _snapshot.error.isEmpty
        ? null
        : Text(
            translate(_snapshot.error),
            style: TextStyle(color: Theme.of(context).colorScheme.error),
          ).paddingOnly(bottom: 12);
    if (!_snapshot.signedIn) return _buildSignedOut(context, error);
    return Column(
      crossAxisAlignment: CrossAxisAlignment.stretch,
      children: [
        Row(children: [
          Expanded(
            child: Text(_snapshot.email,
                overflow: TextOverflow.ellipsis,
                style: Theme.of(context).textTheme.bodySmall),
          ),
          TextButton(onPressed: _signOut, child: Text(translate('Logout'))),
        ]).paddingSymmetric(horizontal: 8),
        if (_connecting) const LinearProgressIndicator(minHeight: 2),
        if (error != null) error.paddingSymmetric(horizontal: 8),
        Expanded(
          child: RefreshIndicator(
            onRefresh: _pullToRefresh,
            child: Obx(() => _buildGroups(
                context, peerSearchText.value.trim().toLowerCase())),
          ),
        ),
      ],
    );
  }

  Widget _buildSignedOut(BuildContext context, Widget? error) {
    final waiting = _snapshot.pending;
    return ListView(
      padding: const EdgeInsets.fromLTRB(16, 24, 16, 16),
      children: [
        if (error != null) error,
        Text(translate(waiting
            ? 'dashboard_finish_sign_in_tip'
            : 'dashboard_devices_phone_tip')),
        const SizedBox(height: 16),
        Align(
          alignment: Alignment.centerLeft,
          child: waiting
              ? OutlinedButton(
                  onPressed: _cancel, child: Text(translate('Cancel')))
              : ElevatedButton(
                  onPressed: _starting || _snapshot.busy ? null : _signIn,
                  child: Text(translate('Login'))),
        ),
      ],
    );
  }

  Widget _buildGroups(BuildContext context, String search) {
    final groups = <String, List<DashboardDevice>>{};
    for (final device in _snapshot.devices) {
      if (!device.matches(search)) continue;
      groups.putIfAbsent(device.group, () => []).add(device);
    }
    if (groups.isEmpty) {
      final empty = _snapshot.busy || !_snapshot.loaded
          ? const SizedBox.shrink()
          : Text(translate(search.isNotEmpty
                  ? 'No results'
                  : 'dashboard_no_devices_tip'))
              .paddingAll(16);
      return ListView(children: [empty]);
    }
    final names = groups.keys.toList()
      ..sort((a, b) {
        if (a.isEmpty) return 1;
        if (b.isEmpty) return -1;
        return a.toLowerCase().compareTo(b.toLowerCase());
      });
    final rows = <Widget>[];
    for (final name in names) {
      final devices = groups[name]!;
      final open = search.isNotEmpty || !_collapsed.contains(name);
      rows.add(_buildGroupHead(context, name, devices.length, open));
      if (open) rows.addAll(devices.map((d) => _buildDevice(context, d)));
    }
    return ListView(
      physics: const AlwaysScrollableScrollPhysics(),
      padding: const EdgeInsets.only(bottom: 16),
      children: rows,
    );
  }

  Widget _buildGroupHead(
      BuildContext context, String name, int count, bool open) {
    final hint = Theme.of(context).hintColor;
    return InkWell(
      onTap: () => setState(() {
        if (!_collapsed.remove(name)) _collapsed.add(name);
      }),
      child: Row(children: [
        Icon(open ? Icons.expand_more : Icons.chevron_right,
            size: 20, color: hint),
        const SizedBox(width: 4),
        Expanded(
          child: Text(name.isEmpty ? translate('No group') : name,
              overflow: TextOverflow.ellipsis,
              style: Theme.of(context).textTheme.titleSmall),
        ),
        Text('$count', style: TextStyle(color: hint)),
      ]).paddingSymmetric(horizontal: 8, vertical: 10),
    );
  }

  Widget _buildDevice(BuildContext context, DashboardDevice device) {
    final dark = Theme.of(context).brightness == Brightness.dark;
    return Semantics(
      button: true,
      label: '${device.title}, ${translate(device.online ? 'Online' : 'Offline')}',
      excludeSemantics: true,
      child: InkWell(
        onTap: () => _open(device),
        child: Row(children: [
          Container(
            width: 50,
            height: 50,
            alignment: Alignment.center,
            decoration: BoxDecoration(
              color: str2color('${device.id}${device.platform}', 0x7f),
              borderRadius: BorderRadius.circular(5),
            ),
            child: getPlatformImage(device.platform, size: 38).paddingAll(6),
          ),
          Expanded(
            child: Container(
              height: 50,
              color: dark ? Theme.of(context).colorScheme.background : Colors.white,
              padding: const EdgeInsets.only(left: 10),
              child: Row(children: [
                Expanded(
                  child: Column(
                    mainAxisAlignment: MainAxisAlignment.center,
                    crossAxisAlignment: CrossAxisAlignment.start,
                    children: [
                      Text(device.title,
                          overflow: TextOverflow.ellipsis,
                          style: Theme.of(context).textTheme.titleSmall),
                      Text(formatID(device.id),
                          overflow: TextOverflow.ellipsis,
                          style: Theme.of(context).textTheme.bodySmall),
                    ],
                  ),
                ),
                Container(
                  width: 10,
                  height: 10,
                  margin: const EdgeInsets.symmetric(horizontal: 16),
                  decoration: BoxDecoration(
                    shape: BoxShape.circle,
                    color: device.online
                        ? const Color(0xFF22C55E)
                        : const Color(0xFFCBD5E1),
                  ),
                ),
              ]),
            ),
          ),
        ]),
      ).paddingSymmetric(horizontal: 8, vertical: 4),
    );
  }
}
