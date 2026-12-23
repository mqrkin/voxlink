%global debug_package %{nil}

Name:           voxlink
Version:        0.1.1
Release:        1%{?dist}
Summary:        Zero-app Android Wi-Fi PipeWire mic and git-aware offline voice dictation
License:        MIT
URL:            https://github.com/mqrkin/voxlink
ExclusiveArch:  x86_64

Requires:       pipewire
Requires:       wl-clipboard
Recommends:     wtype
Recommends:     android-tools
Recommends:     git

%description
Turn any Android phone into a wireless Linux PipeWire microphone (zero Android
app, screen off) plus built-in offline NVIDIA Parakeet TDT 0.6B v3 INT8 and
cloud Groq/OpenAI/local Whisper voice dictation with Git-aware context boosting.

%install
install -Dm755 %{_sourcedir}/voxlink %{buildroot}%{_bindir}/voxlink
install -Dm644 %{_sourcedir}/voxlink.service %{buildroot}/usr/lib/systemd/user/voxlink.service
install -Dm644 %{_sourcedir}/voxlink.desktop %{buildroot}%{_datadir}/applications/voxlink.desktop
install -Dm644 %{_sourcedir}/voxlink.svg %{buildroot}%{_datadir}/icons/hicolor/scalable/apps/voxlink.svg
install -Dm644 %{_sourcedir}/LICENSE %{buildroot}%{_licensedir}/%{name}/LICENSE
install -Dm644 %{_sourcedir}/README.md %{buildroot}%{_docdir}/%{name}/README.md

%files
%{_bindir}/voxlink
/usr/lib/systemd/user/voxlink.service
%{_datadir}/applications/voxlink.desktop
%{_datadir}/icons/hicolor/scalable/apps/voxlink.svg
%{_licensedir}/%{name}/LICENSE
%{_docdir}/%{name}/README.md

%changelog
* Wed Dec 23 2026 mqrkin <https://github.com/mqrkin/voxlink> - 0.1.1-1
- Initial Fedora RPM package with built-in offline Parakeet TDT 0.6B v3 INT8
