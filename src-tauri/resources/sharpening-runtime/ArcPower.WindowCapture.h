#pragma once

#include <chrono>
#include <d3d11.h>
#include <memory>
#include <sstream>
#include <string>
#include <utility>
#include <windows.graphics.capture.h>
#include <windows.graphics.capture.interop.h>
#include <windows.graphics.directx.direct3d11.interop.h>
#include <winrt/Windows.Foundation.h>
#include <winrt/Windows.Graphics.Capture.h>
#include <winrt/Windows.Graphics.DirectX.h>
#include <winrt/Windows.Graphics.DirectX.Direct3D11.h>
#include <wrl/client.h>

using Microsoft::WRL::ComPtr;

// Drains up to maxFrames frames from a fetch callback. Each newer frame
// replaces the previous one, so the caller only ever receives the newest
// available frame. When newestOnly is set, every replaced frame is counted in
// superseded before the shader pass; otherwise the counter is untouched and the
// historical bounded behaviour is unchanged. FrameType needs valid(), close()
// and move support (WindowCapture::Frame and the headless probe's fake both do).
template <typename FrameType, typename Fetch>
FrameType drainCapturedFrames(Fetch&& fetch, unsigned maxFrames, bool newestOnly,
    unsigned long long& superseded) {
  FrameType latest{};
  for (unsigned drained = 0; drained < maxFrames; ++drained) {
    FrameType candidate = fetch();
    if (!candidate.valid()) break;
    if (latest.valid()) {
      if (newestOnly) ++superseded;
      latest.close();
    }
    latest = std::move(candidate);
  }
  return latest;
}

struct RawFrameDrainResult {
  bool recreated{};
  bool hasSurvivor{};
  unsigned long long superseded{};
};

// Drains raw capture frames without extracting surfaces. The caller's pooled
// survivor is held in lastSize/latest. When a content-size change is seen, the
// candidate and any held survivor are closed BEFORE recreatePool is called,
// and no survivor is returned for that tick: Windows.Graphics.Capture Recreate
// discards existing frames, so no old-pool frame may stay checked out or be
// extracted after it. FrameType needs valid(), close() and move support.
template <typename FrameType, typename Fetch, typename ReadSize, typename RecreatePool>
RawFrameDrainResult drainRawCaptureFrames(unsigned maxFrames, bool newestOnly, SIZE& lastSize,
    FrameType& latest, Fetch&& fetch, ReadSize&& readSize, RecreatePool&& recreatePool) {
  RawFrameDrainResult result;
  for (unsigned drained = 0; drained < maxFrames; ++drained) {
    FrameType candidate = fetch();
    if (!candidate.valid()) break;
    SIZE current{};
    if (!readSize(candidate, current) || current.cx <= 0 || current.cy <= 0) {
      candidate.close();
      break;
    }
    if (current.cx != lastSize.cx || current.cy != lastSize.cy) {
      candidate.close();
      if (latest.valid()) {
        if (newestOnly) ++result.superseded;
        latest.close();
        latest = FrameType{};
      }
      lastSize = current;
      recreatePool(current);
      result.recreated = true;
      result.hasSurvivor = false;
      return result;
    }
    if (latest.valid()) {
      if (newestOnly) ++result.superseded;
      latest.close();
    }
    latest = std::move(candidate);
  }
  result.hasSurvivor = latest.valid();
  return result;
}

// Captures one selected HWND through Windows.Graphics.Capture. This keeps the
// capture window-scoped (rather than duplicating the whole desktop) and makes
// the frame texture available to Arc Power's scaler/sharpening render pass.
class WindowCapture {
  struct SignalEvent {
    HANDLE handle{};
    ~SignalEvent() { if (handle) CloseHandle(handle); }
  };

  winrt::Windows::Graphics::Capture::GraphicsCaptureItem item_{nullptr};
  winrt::Windows::Graphics::DirectX::Direct3D11::IDirect3DDevice captureDevice_{nullptr};
  winrt::Windows::Graphics::Capture::Direct3D11CaptureFramePool framePool_{nullptr};
  winrt::Windows::Graphics::Capture::GraphicsCaptureSession session_{nullptr};
  winrt::event_token frameArrived_{};
  SIZE lastSize_{};
  bool started_{};

 public:
  // The WGC frame pool is one buffer deeper than the helper's 2-slot early
  // release ring, so the ring can never occupy every pool buffer and stall
  // capture while a query completes. 3 x 1600x900 BGRA8 is ~17 MB total
  // (~5.8 MB more than the old 2-buffer pool).
  static constexpr UINT kFramePoolCapacity = 3;

  struct Frame {
    // Keep the WGC frame checked out for as long as the caller may consume its
    // surface. The texture's COM reference alone does not release the frame-pool
    // slot or guarantee the frame's documented lifetime.
    winrt::Windows::Graphics::Capture::Direct3D11CaptureFrame captureFrame{nullptr};
    ComPtr<ID3D11Texture2D> texture;
    UINT width{};
    UINT height{};
    long long timestamp100ns{};

    Frame() = default;
    Frame(const Frame&) = delete;
    Frame& operator=(const Frame&) = delete;
    Frame(Frame&& other) noexcept { *this = std::move(other); }
    Frame& operator=(Frame&& other) noexcept {
      if (this != &other) {
        close();
        captureFrame = std::move(other.captureFrame);
        texture = std::move(other.texture);
        width = std::exchange(other.width, 0);
        height = std::exchange(other.height, 0);
        timestamp100ns = std::exchange(other.timestamp100ns, 0);
      }
      return *this;
    }
    bool valid() const noexcept { return texture && width && height; }
    void close() noexcept {
      texture.Reset();
      try { if (captureFrame) captureFrame.Close(); } catch (...) {}
      captureFrame = nullptr;
      width = height = 0;
      timestamp100ns = 0;
    }
    ~Frame() { close(); }
  };

  WindowCapture() = default;
  WindowCapture(const WindowCapture&) = delete;
  WindowCapture& operator=(const WindowCapture&) = delete;
  ~WindowCapture() { stop(); }

  // Optional on older Windows versions. Failure keeps capture available with
  // the OS default; report actual setter/getter results rather than claiming
  // that the requested cadence was applied.
  // Requests MinUpdateInterval in 100 ns units (default 0 = OS default) and
  // reports requested vs getter readback plus settingValidated. The CLI/env
  // diagnostic --capture-interval-ms resolves to this value; a value that does
  // not validate is reported, never claimed as applied.
  static bool configureMinUpdateInterval(IUnknown* session, long long requested100ns = 0,
      void (*log)(const std::string&) = nullptr) {
    using Session5 = ABI::Windows::Graphics::Capture::IGraphicsCaptureSession5;
    ComPtr<Session5> session5;
    const HRESULT queryHr = session ? session->QueryInterface(IID_PPV_ARGS(&session5)) : E_POINTER;
    bool applied = false;
    std::ostringstream info;
    info << "INFO CAPTURE_INTERVAL requested100ns=" << requested100ns << " queryHRESULT=0x" << std::hex
         << static_cast<unsigned long>(queryHr);
    if (SUCCEEDED(queryHr) && session5) {
      ABI::Windows::Foundation::TimeSpan desired{};
      desired.Duration = requested100ns;
      const HRESULT setHr = session5->put_MinUpdateInterval(desired);
      ABI::Windows::Foundation::TimeSpan readback{};
      const HRESULT getHr = session5->get_MinUpdateInterval(&readback);
      info << " setHRESULT=0x" << static_cast<unsigned long>(setHr)
           << " getHRESULT=0x" << static_cast<unsigned long>(getHr);
      if (SUCCEEDED(getHr)) info << " readback100ns=" << std::dec << readback.Duration;
      applied = SUCCEEDED(setHr) && SUCCEEDED(getHr) && readback.Duration == requested100ns;
    }
    info << " settingValidated=" << (applied ? "true" : "false");
    if (log) log(info.str());
    return applied;
  }

  // Windows 11 only (IGraphicsCaptureSession3, contract v12). Requests the
  // once-per-process borderless capture access and clears IsBorderRequired on
  // this session. Windows 10 lacks the interface: log the failed query, return
  // false and keep capture running with the OS border (never throw). The
  // getter readback proves only that the session accepted the property, not
  // that the compositor actually hid the border (a disabled Windows 11
  // Settings > Privacy & security > Screenshot borders toggle keeps it).
  static bool configureCaptureBorder(IUnknown* session, void (*log)(const std::string&) = nullptr) {
    using Session3 = ABI::Windows::Graphics::Capture::IGraphicsCaptureSession3;
    ComPtr<Session3> session3;
    const HRESULT queryHr = session ? session->QueryInterface(IID_PPV_ARGS(&session3)) : E_POINTER;
    bool applied = false;
    std::ostringstream info;
    info << "INFO CAPTURE_BORDER requested=false queryHRESULT=0x" << std::hex
         << static_cast<unsigned long>(queryHr);
    if (SUCCEEDED(queryHr) && session3) {
      struct AccessResult {
        HRESULT hr = E_FAIL;
        int status = -1;
      };
      static const AccessResult access = []() {
        AccessResult result{};
        try {
          auto operation =
              winrt::Windows::Graphics::Capture::GraphicsCaptureAccess::RequestAccessAsync(
                  winrt::Windows::Graphics::Capture::GraphicsCaptureAccessKind::Borderless);
          if (operation.wait_for(std::chrono::seconds(2))
              == winrt::Windows::Foundation::AsyncStatus::Completed) {
            result.status = static_cast<int>(operation.GetResults());
            result.hr = S_OK;
          } else {
            result.hr = HRESULT_FROM_WIN32(ERROR_TIMEOUT);
          }
        } catch (const winrt::hresult_error& error) {
          result.hr = error.code();
        } catch (...) {
          result.hr = E_FAIL;
        }
        return result;
      }();
      HRESULT setHr = E_FAIL;
      HRESULT getHr = E_FAIL;
      boolean readback = TRUE;
      try {
        setHr = session3->put_IsBorderRequired(static_cast<boolean>(false));
        getHr = session3->get_IsBorderRequired(&readback);
      } catch (...) {
        // ABI setters/getters report failures through HRESULT; an unexpected
        // projection exception is logged as not applied and never rethrown.
      }
      const bool readbackRequired = readback != FALSE;
      applied = SUCCEEDED(setHr) && SUCCEEDED(getHr) && !readbackRequired;
      info << " accessHRESULT=0x" << std::hex << static_cast<unsigned long>(access.hr)
           << " accessStatus=" << std::dec << access.status
           << " setHRESULT=0x" << std::hex << static_cast<unsigned long>(setHr)
           << " getHRESULT=0x" << std::hex << static_cast<unsigned long>(getHr)
           << " readbackBorderRequired=" << (readbackRequired ? "true" : "false");
    } else {
      info << " accessHRESULT=skipped accessStatus=skipped setHRESULT=skipped getHRESULT=skipped"
              " readbackBorderRequired=unknown reason=session3-unavailable";
    }
    // readback is property-level evidence only; it does not prove the border
    // is visually gone (privacy toggle/policy can still force it).
    info << " visualProof=false settingValidated=" << (applied ? "true" : "false");
    if (log) log(info.str());
    return applied;
  }

  bool start(HWND target, ID3D11Device* device, HANDLE frameEvent, void (*log)(const std::string&) = nullptr,
      long long minUpdateInterval100ns = 0) {
    stop();
    if (!target || !IsWindow(target) || !device || !frameEvent) return false;
    if (!winrt::Windows::Graphics::Capture::GraphicsCaptureSession::IsSupported()) return false;

    Microsoft::WRL::ComPtr<IDXGIDevice> dxgiDevice;
    winrt::check_hresult(device->QueryInterface(IID_PPV_ARGS(&dxgiDevice)));
    winrt::check_hresult(CreateDirect3D11DeviceFromDXGIDevice(
        dxgiDevice.Get(), reinterpret_cast<::IInspectable**>(winrt::put_abi(captureDevice_))));

    auto factory = winrt::get_activation_factory<winrt::Windows::Graphics::Capture::GraphicsCaptureItem>();
    auto interop = factory.as<IGraphicsCaptureItemInterop>();
    winrt::check_hresult(interop->CreateForWindow(target,
        winrt::guid_of<winrt::Windows::Graphics::Capture::GraphicsCaptureItem>(),
        winrt::put_abi(item_)));

    const auto size = item_.Size();
    if (size.Width <= 0 || size.Height <= 0) { stop(); return false; }
    lastSize_ = SIZE{size.Width, size.Height};
    auto signal = std::make_shared<SignalEvent>();
    if (!DuplicateHandle(GetCurrentProcess(), frameEvent, GetCurrentProcess(), &signal->handle,
            0, FALSE, DUPLICATE_SAME_ACCESS)) {
      winrt::check_hresult(HRESULT_FROM_WIN32(GetLastError()));
    }
    framePool_ = winrt::Windows::Graphics::Capture::Direct3D11CaptureFramePool::CreateFreeThreaded(
        captureDevice_, winrt::Windows::Graphics::DirectX::DirectXPixelFormat::B8G8R8A8UIntNormalized,
        kFramePoolCapacity, size);
    frameArrived_ = framePool_.FrameArrived([signal](const auto&, const auto&) {
      if (signal->handle) SetEvent(signal->handle);
    });
    session_ = framePool_.CreateCaptureSession(item_);
    session_.IsCursorCaptureEnabled(false);
    configureCaptureBorder(reinterpret_cast<IUnknown*>(winrt::get_abi(session_)), log);
    configureMinUpdateInterval(reinterpret_cast<IUnknown*>(winrt::get_abi(session_)), minUpdateInterval100ns, log);
    session_.StartCapture();
    started_ = true;
    return true;
  }

  // Bounded drain: the newest of at most kFramePoolCapacity pooled frames,
  // with no superseded accounting. Bound each drain so a continuously arriving
  // stream cannot keep this worker from returning to message processing.
  Frame nextFrame(ID3D11Device* device) {
    return drainFramePool(device, kFramePoolCapacity, false, nullptr);
  }

  // --newest-only=1 (and the pending latest-wins path): drain queued raw
  // capture frames, bounded to pool capacity + 1, and count each replaced
  // frame in superseded. Only the survivor's surface/texture is extracted for
  // the copy/shader pass; older frames are closed without surface access.
  Frame nextNewestFrame(ID3D11Device* device, unsigned long long& superseded) {
    return drainFramePool(device, kFramePoolCapacity + 1, true, &superseded);
  }

 private:
  // A checked-out capture frame before surface/texture extraction.
  struct RawCaptureFrame {
    winrt::Windows::Graphics::Capture::Direct3D11CaptureFrame frame{nullptr};
    RawCaptureFrame() = default;
    RawCaptureFrame(const RawCaptureFrame&) = delete;
    RawCaptureFrame& operator=(const RawCaptureFrame&) = delete;
    RawCaptureFrame(RawCaptureFrame&& other) noexcept : frame(std::move(other.frame)) {}
    RawCaptureFrame& operator=(RawCaptureFrame&& other) noexcept {
      if (this != &other) {
        close();
        frame = std::move(other.frame);
      }
      return *this;
    }
    bool valid() const noexcept { return static_cast<bool>(frame); }
    void close() noexcept {
      try { if (frame) frame.Close(); } catch (...) {}
      frame = nullptr;
    }
    ~RawCaptureFrame() { close(); }
  };

  Frame extractCapturedFrame(RawCaptureFrame raw) {
    Frame candidate;
    if (!raw.frame) return candidate;
    const auto contentSize = raw.frame.ContentSize();
    if (contentSize.Width <= 0 || contentSize.Height <= 0) return candidate;
    auto surface = raw.frame.Surface();
    auto access = surface.as<::Windows::Graphics::DirectX::Direct3D11::IDirect3DDxgiInterfaceAccess>();
    ComPtr<ID3D11Texture2D> texture;
    winrt::check_hresult(access->GetInterface(IID_PPV_ARGS(&texture)));
    D3D11_TEXTURE2D_DESC desc{};
    texture->GetDesc(&desc);
    if (desc.Width < static_cast<UINT>(contentSize.Width) || desc.Height < static_cast<UINT>(contentSize.Height)
        || desc.Format != DXGI_FORMAT_B8G8R8A8_UNORM) return candidate;
    candidate.texture = std::move(texture);
    candidate.width = static_cast<UINT>(contentSize.Width);
    candidate.height = static_cast<UINT>(contentSize.Height);
    candidate.timestamp100ns = raw.frame.SystemRelativeTime().count();
    candidate.captureFrame = std::move(raw.frame);
    return candidate;
  }

  Frame drainFramePool(ID3D11Device* device, unsigned maxFrames, bool newestOnly,
      unsigned long long* superseded) {
    if (!started_ || !device) return Frame{};
    RawCaptureFrame latest;
    const RawFrameDrainResult drain = drainRawCaptureFrames(maxFrames, newestOnly, lastSize_, latest,
        [&]() -> RawCaptureFrame {
          RawCaptureFrame candidate;
          candidate.frame = framePool_.TryGetNextFrame();
          return candidate;
        },
        [](RawCaptureFrame& candidate, SIZE& current) {
          if (!candidate.frame) return false;
          const auto contentSize = candidate.frame.ContentSize();
          if (contentSize.Width <= 0 || contentSize.Height <= 0) return false;
          current = SIZE{static_cast<LONG>(contentSize.Width), static_cast<LONG>(contentSize.Height)};
          return true;
        },
        [&](const SIZE& size) {
          framePool_.Recreate(captureDevice_, winrt::Windows::Graphics::DirectX::DirectXPixelFormat::B8G8R8A8UIntNormalized,
              kFramePoolCapacity, winrt::Windows::Graphics::SizeInt32{size.cx, size.cy});
        });
    if (superseded && newestOnly) *superseded += drain.superseded;
    if (drain.recreated) return Frame{};
    return extractCapturedFrame(std::move(latest));
  }

 public:
  bool active() const noexcept { return started_; }

  void stop() noexcept {
    started_ = false;
    try {
      if (framePool_ && frameArrived_.value) framePool_.FrameArrived(frameArrived_);
    } catch (...) {}
    frameArrived_ = {};
    try { if (session_) session_.Close(); } catch (...) {}
    try { if (framePool_) framePool_.Close(); } catch (...) {}
    session_ = nullptr;
    framePool_ = nullptr;
    item_ = nullptr;
    captureDevice_ = nullptr;
    lastSize_ = {};
  }
};
