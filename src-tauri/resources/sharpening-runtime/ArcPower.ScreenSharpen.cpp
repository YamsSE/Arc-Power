#include <windows.h>
#include <windowsx.h>
#include <d3d11.h>
#include <dxgi1_3.h>
#include <dxgi1_4.h>
#include <dcomp.h>
#include <dwmapi.h>
#include <d3dcompiler.h>
#include <winrt/base.h>
#include "ArcPower.WindowCapture.h"
#include <wrl/client.h>
#include <atomic>
#include <algorithm>
#include <bit>
#include <climits>
#include <chrono>
#include <cmath>
#include <cstdint>
#include <cstdio>
#include <cstdlib>
#include <cstring>
#include <iterator>
#include <iostream>
#include <mutex>
#include <condition_variable>
#include <deque>
#include <sstream>
#include <stdexcept>
#include <string>
#include <string_view>
#include <thread>
#include <unordered_map>
#include <unordered_set>
#include <utility>
#include <vector>

using Microsoft::WRL::ComPtr;
using namespace winrt;

namespace {

constexpr wchar_t kOverlayClass[] = L"ArcPowerScreenSharpenOverlayV1";
constexpr char kShader[] = R"(
Texture2D image : register(t0); SamplerState samp : register(s0);
cbuffer Params : register(b0) { float2 invSize; float amount; float pad; };
struct VOut { float4 pos : SV_Position; float2 uv : TEXCOORD0; };
VOut VS(uint id : SV_VertexID) {
  VOut o; float2 p=float2((id<<1)&2,id&2); o.uv=p;
  o.pos=float4(p*float2(2,-2)+float2(-1,1),0,1); return o;
}
float4 PS(VOut i) : SV_Target {
  float4 c=image.Sample(samp,i.uv);
  if(amount<=0.0) return c;
  float3 n=image.Sample(samp,i.uv+float2(0,-invSize.y)).rgb;
  float3 s=image.Sample(samp,i.uv+float2(0, invSize.y)).rgb;
  float3 e=image.Sample(samp,i.uv+float2(invSize.x,0)).rgb;
  float3 w=image.Sample(samp,i.uv+float2(-invSize.x,0)).rgb;
  float3 detail=clamp(c.rgb-(n+s+e+w)*0.25,-0.20,0.20);
  c.rgb=saturate(c.rgb+amount*detail); return c;
})";

constexpr char kLanczosShader[] = R"(
Texture2D image : register(t0); SamplerState samp : register(s0);
cbuffer Params : register(b0) { float2 sourceSize; float2 destinationSize; uint axis; uint3 padding; };
struct VOut { float4 pos : SV_Position; float2 uv : TEXCOORD0; };
VOut VS(uint id : SV_VertexID) {
  VOut o; float2 p=float2((id<<1)&2,id&2); o.uv=p;
  o.pos=float4(p*float2(2,-2)+float2(-1,1),0,1); return o;
}
float sinc(float x) { if (abs(x) < 0.00001) return 1.0; x *= 3.14159265359; return sin(x) / x; }
float lanczos(float x) { x = abs(x); return x < 3.0 ? sinc(x) * sinc(x / 3.0) : 0.0; }
float4 ResizePS(VOut i) : SV_Target {
  float sourceLength = axis == 0 ? sourceSize.x : sourceSize.y;
  float destinationLength = axis == 0 ? destinationSize.x : destinationSize.y;
  float coordinate = (axis == 0 ? i.uv.x : i.uv.y) * sourceLength - 0.5;
  float scale = sourceLength / destinationLength;
  float support = max(1.0, scale) * 3.0;
  int first = (int)ceil(coordinate - support);
  int last = (int)floor(coordinate + support);
  float4 total = 0.0; float weightTotal = 0.0;
  [loop] for (int sampleIndex = first; sampleIndex <= last; ++sampleIndex) {
    float distance = (sampleIndex - coordinate) / max(1.0, scale);
    float weight = lanczos(distance);
    float2 uv = i.uv;
    if (axis == 0) uv.x = (sampleIndex + 0.5) / sourceSize.x;
    else uv.y = (sampleIndex + 0.5) / sourceSize.y;
    total += image.Sample(samp, uv) * weight;
    weightTotal += weight;
  }
  return weightTotal > 0.00001 ? total / weightTotal : image.Sample(samp, i.uv);
})";

struct Command { DWORD pid{}; int percent{}; bool asr{}; bool scale{}; unsigned long long revision{}; unsigned long long expectedCreation{}; };
std::mutex g_commandMutex;
Command g_command;
std::atomic<bool> g_stop{false};
std::atomic<DWORD> g_mainThreadId{0};
// Wakes the main thread's message wait immediately when STOP/EOF/Ctrl-C sets
// g_stop, so a deadline wait need not slice into 2 ms polls just to notice.
void requestStop() {
  g_stop.store(true);
  const DWORD thread = g_mainThreadId.load();
  if (thread) PostThreadMessageW(thread, WM_NULL, 0, 0);
}
std::mutex g_outputMutex;
// Captured before wmain so the +Nms timestamp on the first status line is
// monotonic time since process start, not since the first status call.
const long long g_logStartQpc = [] { LARGE_INTEGER value{}; QueryPerformanceCounter(&value); return value.QuadPart; }();
// Diagnostic timestamp prefix, enabled only by the explicit --log-timestamps
// CLI flag. It is deliberately not selectable from the environment: a managed
// app launch inherits the app's environment, and both protocol consumers anchor
// on unprefixed READY/ACTIVE/IDLE records, so an inherited variable must never
// be able to prefix them.
bool g_logTimestampsEnabled = false;
void warning(const std::string& text);

struct MouseForwardState {
  HWND game{};
  HWND inputTarget{};
  RECT viewport{};
  // Combined ASR+AIS only: the visible image band and the source client
  // screen rect. The host input region is the union (asrHostRegion) of both.
  RECT visible{};
  RECT source{};
  UINT sourceWidth{};
  UINT sourceHeight{};
  unsigned buttons{};
  DWORD gamePid{};
};
MouseForwardState g_mouse;
enum MouseButton : unsigned { kLeft = 1, kRight = 2, kMiddle = 4, kX1 = 8, kX2 = 16 };

struct ButtonMessages { unsigned bit; UINT down, twice, up, key, vk, xbutton; };
constexpr ButtonMessages kButtonMessages[] = {
  {kLeft, WM_LBUTTONDOWN, WM_LBUTTONDBLCLK, WM_LBUTTONUP, MK_LBUTTON, VK_LBUTTON, 0},
  {kRight, WM_RBUTTONDOWN, WM_RBUTTONDBLCLK, WM_RBUTTONUP, MK_RBUTTON, VK_RBUTTON, 0},
  {kMiddle, WM_MBUTTONDOWN, WM_MBUTTONDBLCLK, WM_MBUTTONUP, MK_MBUTTON, VK_MBUTTON, 0},
  {kX1, WM_XBUTTONDOWN, WM_XBUTTONDBLCLK, WM_XBUTTONUP, MK_XBUTTON1, VK_XBUTTON1, XBUTTON1},
  {kX2, WM_XBUTTONDOWN, WM_XBUTTONDBLCLK, WM_XBUTTONUP, MK_XBUTTON2, VK_XBUTTON2, XBUTTON2},
};
const ButtonMessages* buttonEdge(UINT msg, WPARAM keys) {
  for (const auto& b : kButtonMessages)
    if ((msg == b.down || msg == b.twice || msg == b.up) && (!b.xbutton || b.xbutton == GET_XBUTTON_WPARAM(keys))) return &b;
  return nullptr;
}

struct MouseEvent {
  HWND target{}; UINT message{}; WPARAM wparam{}; LPARAM lparam{}; bool releaseAll{};
  HWND gameRoot{}; DWORD processId{};
  bool foregroundOnly{};
};
struct HeldButtonsState { HWND gameRoot{}; DWORD processId{}; unsigned buttons{}; LPARAM lastClientPoint{}; };
constexpr size_t kMaxQueuedMouseMoves = 8;

void enqueueBoundedMouseMove(std::deque<MouseEvent>& events, MouseEvent event, size_t maxMoves,
    size_t& droppedMoves, size_t& coalescedMoves) {
  if (event.message == WM_MOUSEMOVE && !event.releaseAll) {
    if (!events.empty()) {
      auto& last = events.back();
      if (last.message == WM_MOUSEMOVE && !last.releaseAll && last.target == event.target && last.wparam == event.wparam) {
        last = event;
        ++coalescedMoves;
        return;
      }
    }
    maxMoves = (std::max)(size_t{1}, maxMoves);
    const size_t pendingMoves = static_cast<size_t>(std::count_if(events.begin(), events.end(), [](const MouseEvent& queued) {
      return queued.message == WM_MOUSEMOVE && !queued.releaseAll;
    }));
    if (pendingMoves >= maxMoves) {
      const auto oldestMove = std::find_if(events.begin(), events.end(), [](const MouseEvent& queued) {
        return queued.message == WM_MOUSEMOVE && !queued.releaseAll;
      });
      if (oldestMove != events.end()) { events.erase(oldestMove); ++droppedMoves; }
    }
  }
  events.push_back(event);
}

void eraseQueuedGameEvents(std::deque<MouseEvent>& events, HWND gameRoot, DWORD processId) {
  events.erase(std::remove_if(events.begin(), events.end(), [&](const MouseEvent& event) {
    return !event.releaseAll && event.gameRoot == gameRoot && event.processId == processId;
  }), events.end());
}

std::vector<HWND> heldTargetsForGame(const std::unordered_map<HWND, HeldButtonsState>& held,
    HWND gameRoot, DWORD processId) {
  std::vector<HWND> targets;
  for (const auto& [target, state] : held)
    if (state.buttons && state.gameRoot == gameRoot && state.processId == processId) targets.push_back(target);
  return targets;
}

LPARAM heldClientPointForTarget(const std::unordered_map<HWND, HeldButtonsState>& held, HWND target,
    HWND gameRoot, DWORD processId) {
  const auto found = held.find(target);
  if (found == held.end() || found->second.gameRoot != gameRoot || found->second.processId != processId) return 0;
  return found->second.lastClientPoint;
}

bool windowIdentityMatches(bool isWindow, DWORD actualPid, HWND actualRoot, HWND expectedRoot, DWORD expectedPid) {
  return isWindow && expectedRoot && expectedPid && actualRoot == expectedRoot && actualPid == expectedPid;
}

bool windowBelongsToGame(HWND target, HWND gameRoot, DWORD processId) {
  if (!target || !gameRoot || !processId || !IsWindow(target)) return false;
  DWORD actualPid{}; GetWindowThreadProcessId(target, &actualPid);
  HWND actualRoot = GetAncestor(target, GA_ROOT);
  return windowIdentityMatches(true, actualPid, actualRoot, gameRoot, processId);
}

using SteadyTime = std::chrono::steady_clock::time_point;
SteadyTime selectCleanupDeadline(SteadyTime normalDeadline, bool shutdownStarted, SteadyTime sharedShutdownDeadline) {
  return shutdownStarted ? sharedShutdownDeadline : normalDeadline;
}

bool releaseAlreadyScheduled(const std::deque<MouseEvent>& events, bool activeRelease,
    HWND activeRoot, DWORD activePid, HWND requestedRoot, DWORD requestedPid) {
  if (activeRelease && activeRoot == requestedRoot && activePid == requestedPid) return true;
  return std::any_of(events.begin(), events.end(), [&](const MouseEvent& event) {
    return event.releaseAll && event.gameRoot == requestedRoot && event.processId == requestedPid;
  });
}

void forgetGameWithoutHeldButtons(std::vector<std::pair<HWND, DWORD>>& games,
    const std::unordered_map<HWND, HeldButtonsState>& held, HWND gameRoot, DWORD processId) {
  const bool stillHeld = std::any_of(held.begin(), held.end(), [&](const auto& entry) {
    return entry.second.buttons && entry.second.gameRoot == gameRoot && entry.second.processId == processId;
  });
  if (stillHeld) return;
  games.erase(std::remove(games.begin(), games.end(), std::make_pair(gameRoot, processId)), games.end());
}

// Pruning invalid held/suppressed targets is not needed for a coalesced
// WM_MOUSEMOVE: the worker revalidates the target before delivery. Button,
// wheel, release and stop/clear events still prune under the lock.
bool mouseEventPrunesHeldTargets(UINT message, bool releaseAll) {
  return !(message == WM_MOUSEMOVE && !releaseAll);
}

class MouseDispatcher {
 public:
  struct ProbeStats {
    size_t timeouts{};
    size_t timeoutWarnings{};
    size_t droppedDowns{};
    size_t suppressedUps{};
    bool posted{};
    unsigned held{};
  };
  struct AggregateStats {
    size_t timeouts{};
    size_t timeoutWarnings{};
    size_t droppedDowns{};
    size_t suppressedUps{};
    size_t postedTargets{};
    unsigned heldButtons{};
  };
  MouseDispatcher() : worker_([this] { dispatch(); }) {}
  ~MouseDispatcher() { stop(); }
  void enqueue(MouseEvent event) {
    std::lock_guard<std::mutex> lock(mutex_);
    if (stopping_) return;
    if (mouseEventPrunesHeldTargets(event.message, event.releaseAll)) pruneInvalidHeldTargetsLocked();
    if (!windowBelongsToGame(event.target, event.gameRoot, event.processId)) {
      if (!invalidIdentityWarned_) {
        invalidIdentityWarned_ = true;
        warning("rejected forwarded mouse event without a valid bound game HWND/PID identity");
      }
      return;
    }
    rememberGameLocked(event.gameRoot, event.processId);
    const auto* edge = buttonEdge(event.message, event.wparam);
    const bool isMove = event.message == WM_MOUSEMOVE && !event.releaseAll;
    const bool isUp = edge && event.message == edge->up;
    const bool isDown = edge && event.message != edge->up;
    if (isUp) {
      auto it = suppressedButtons_.find(event.target);
      if (it != suppressedButtons_.end() && (it->second & edge->bit)) {
        it->second &= ~edge->bit;
        if (!it->second) suppressedButtons_.erase(it);
        ++suppressedUps_;
        return;
      }
    }
    if (isMove) {
      size_t dropped{};
      enqueueBoundedMouseMove(events_, event, kMaxQueuedMouseMoves, dropped, coalescedMoves_);
      if (dropped) {
        droppedMoves_ += dropped;
        if (!moveOverflowReported_) {
          moveOverflowReported_ = true;
          warning("mouse forwarding queue discarded stale WM_MOUSEMOVE samples to preserve responsiveness");
        }
      }
      ready_.notify_one();
      return;
    }
    const auto nonMoveQueued = [&] {
      return static_cast<size_t>(std::count_if(events_.begin(), events_.end(), [](const MouseEvent& queued) {
        return !queued.releaseAll && queued.message != WM_MOUSEMOVE;
      }));
    };
    if (isDown) {
      if (nonMoveQueued() >= kMaxQueuedNonMove) {
        // Only ever drop downs, and suppress their matching up.
        suppressedButtons_[event.target] |= edge->bit;
        ++droppedDowns_;
        return;
      }
      auto it = suppressedButtons_.find(event.target);
      if (it != suppressedButtons_.end()) {
        it->second &= ~edge->bit;
        if (!it->second) suppressedButtons_.erase(it);
      }
    } else if (nonMoveQueued() >= kMaxQueuedNonMove) {
      // Ups and wheels are never dropped: retire the oldest queued down (with
      // suppression) to keep room instead.
      auto oldestDown = std::find_if(events_.begin(), events_.end(), [](const MouseEvent& queued) {
        if (queued.releaseAll || queued.message == WM_MOUSEMOVE) return false;
        const auto* queuedEdge = buttonEdge(queued.message, queued.wparam);
        return queuedEdge && queued.message != queuedEdge->up;
      });
      if (oldestDown != events_.end()) {
        const auto* queuedEdge = buttonEdge(oldestDown->message, oldestDown->wparam);
        suppressedButtons_[oldestDown->target] |= queuedEdge->bit;
        events_.erase(oldestDown);
        ++droppedDowns_;
      }
    }
    events_.push_back(event);
    ready_.notify_one();
  }
  void clearAndRelease(HWND gameRoot, DWORD processId) {
    std::lock_guard<std::mutex> lock(mutex_);
    if (!stopping_ && windowBelongsToGame(gameRoot, gameRoot, processId)) {
      pruneInvalidHeldTargetsLocked();
      rememberGameLocked(gameRoot, processId);
      eraseQueuedGameEvents(events_, gameRoot, processId);
      // The single dispatcher can currently be inside a synchronous send.
      // This root sentinel runs after it returns and then reads the updated
      // per-child held-button map, covering a down that was in flight here.
      events_.push_back({gameRoot, 0, 0, 0, true, gameRoot, processId});
      ready_.notify_one();
    }
  }
  void stop() {
    {
      std::lock_guard<std::mutex> lock(mutex_);
      if (!stopping_) {
        pruneInvalidHeldTargetsLocked();
        shutdownDeadline_ = std::chrono::steady_clock::now() + std::chrono::milliseconds(500);
        shutdownDeadlineSet_ = true;
        events_.erase(std::remove_if(events_.begin(), events_.end(), [](const MouseEvent& event) { return !event.releaseAll; }), events_.end());
        for (const auto& [gameRoot, processId] : knownGames_) {
          const bool alreadyQueued = releaseAlreadyScheduled(events_, activeRelease_, activeReleaseRoot_, activeReleasePid_, gameRoot, processId);
          if (!alreadyQueued) events_.push_back({gameRoot, 0, 0, 0, true, gameRoot, processId});
        }
      }
      std::deque<MouseEvent> releases;
      for (auto it = events_.rbegin(); it != events_.rend(); ++it) {
        const bool alreadyQueued = std::any_of(releases.begin(), releases.end(), [&](const MouseEvent& candidate) {
          return candidate.gameRoot == it->gameRoot && candidate.processId == it->processId;
        });
        if (!alreadyQueued) releases.push_front(*it);
      }
      events_.swap(releases);
      stopping_ = true; ready_.notify_one();
    }
    if (worker_.joinable()) worker_.join();
  }
  ProbeStats statsFor(HWND target) const {
    std::lock_guard<std::mutex> lock(mutex_);
    ProbeStats stats;
    stats.timeouts = timeouts_;
    stats.timeoutWarnings = timeoutWarnings_;
    stats.droppedDowns = droppedDowns_;
    stats.suppressedUps = suppressedUps_;
    stats.posted = postedTargets_.count(target) != 0;
    const auto found = heldButtons_.find(target);
    stats.held = found != heldButtons_.end() ? found->second.buttons : 0;
    return stats;
  }
  AggregateStats aggregateStats() const {
    std::lock_guard<std::mutex> lock(mutex_);
    AggregateStats stats;
    stats.timeouts = timeouts_;
    stats.timeoutWarnings = timeoutWarnings_;
    stats.droppedDowns = droppedDowns_;
    stats.suppressedUps = suppressedUps_;
    stats.postedTargets = postedTargets_.size();
    for (const auto& entry : heldButtons_) stats.heldButtons += std::popcount(entry.second.buttons);
    return stats;
  }
 private:
  static constexpr DWORD kSendTimeoutMs = 50;
  static constexpr DWORD kButtonSendTimeoutMs = 200;
  static constexpr size_t kMaxQueuedNonMove = 32;
  bool sendButtonEvent(const MouseEvent& event, bool isDown, bool upOrWheel) {
    bool delivered = false;
    bool timedOut = false;
    bool accessDenied = false;
    DWORD_PTR ignored{};
    if (SendMessageTimeoutW(event.target, event.message, event.wparam, event.lparam,
        SMTO_ABORTIFHUNG | SMTO_BLOCK, kButtonSendTimeoutMs, &ignored)) {
      delivered = true;
    } else {
      const DWORD err = GetLastError();
      if (err == ERROR_TIMEOUT) timedOut = true;
      else if (err == ERROR_ACCESS_DENIED) accessDenied = true;
    }
    if (!delivered && upOrWheel && windowBelongsToGame(event.target, event.gameRoot, event.processId)) {
      if (PostMessageW(event.target, event.message, event.wparam, event.lparam)) {
        delivered = true;
        std::lock_guard<std::mutex> lock(mutex_);
        postedTargets_.insert(event.target);
      }
    }
    if (timedOut) {
      bool warnNow = false;
      {
        std::lock_guard<std::mutex> lock(mutex_);
        ++timeouts_;
        // A timed-out down is not re-posted, but it may still be processed by
        // the game thread; treat it as possibly delivered and enter sticky
        // ordered posted mode so its matching up (and later events) queue
        // behind it and can never be suppressed.
        if (isDown) postedTargets_.insert(event.target);
        if (!timeoutWarned_.count(event.target)) {
          timeoutWarned_.insert(event.target);
          ++timeoutWarnings_;
          warnNow = true;
        }
      }
      if (warnNow)
        warning("game UI thread did not respond to forwarded mouse input within the timeout; treating button input as possibly delivered and posting later events in order");
      if (isDown) delivered = true;
    }
    if (!delivered && accessDenied)
      warning("game rejected forwarded mouse input; input compatibility is not guaranteed");
    return delivered;
  }
  void dispatch() {
    for (;;) {
      MouseEvent event;
      {
        std::unique_lock<std::mutex> lock(mutex_);
        ready_.wait(lock, [&] { return stopping_ || !events_.empty(); });
        if (events_.empty() && stopping_) return;
        event = events_.front(); events_.pop_front();
        if (event.releaseAll) {
          activeRelease_ = true; activeReleaseRoot_ = event.gameRoot; activeReleasePid_ = event.processId;
        }
      }
      if (event.releaseAll) {
        releaseGameTree(event.gameRoot, event.processId);
        {
          std::lock_guard<std::mutex> lock(mutex_);
          activeRelease_ = false; activeReleaseRoot_ = nullptr; activeReleasePid_ = 0;
        }
        continue;
      }
      if (!windowBelongsToGame(event.target, event.gameRoot, event.processId)
          || (event.foregroundOnly && GetForegroundWindow() != event.gameRoot)) continue;
      const auto* edge = buttonEdge(event.message, event.wparam);
      const unsigned button = edge ? edge->bit : 0;
      const bool isDown = edge && event.message != edge->up;
      const bool isUp = edge && event.message == edge->up;
      const bool isMove = event.message == WM_MOUSEMOVE;
      const bool isWheel = event.message == WM_MOUSEWHEEL || event.message == WM_MOUSEHWHEEL;
      if (isUp) {
        bool suppressed = false;
        {
          std::lock_guard<std::mutex> lock(mutex_);
          auto it = suppressedButtons_.find(event.target);
          if (it != suppressedButtons_.end() && (it->second & button)) {
            it->second &= ~button;
            if (!it->second) suppressedButtons_.erase(it);
            ++suppressedUps_;
            suppressed = true;
            auto held = heldButtons_.find(event.target);
            if (held != heldButtons_.end() && held->second.gameRoot == event.gameRoot && held->second.processId == event.processId) {
              held->second.buttons &= ~button;
              if (!held->second.buttons) heldButtons_.erase(held);
            }
          }
        }
        if (suppressed) continue;
      }
      bool posted = false;
      {
        std::lock_guard<std::mutex> lock(mutex_);
        posted = postedTargets_.count(event.target) != 0;
      }
      bool delivered = false;
      bool timedOut = false;
      bool accessDenied = false;
      if (posted) {
        // Sticky ordered posted mode: every later event for this target is
        // queued behind earlier posted events so a synchronous send cannot
        // overtake a posted up.
        delivered = PostMessageW(event.target, event.message, event.wparam, event.lparam) != FALSE;
        if (!delivered) accessDenied = GetLastError() == ERROR_ACCESS_DENIED;
      } else if (isMove) {
        DWORD_PTR ignored{};
        delivered = SendMessageTimeoutW(event.target, event.message, event.wparam, event.lparam,
            SMTO_ABORTIFHUNG | SMTO_BLOCK, kSendTimeoutMs, &ignored) != FALSE;
        if (!delivered) {
          const DWORD err = GetLastError();
          if (err == ERROR_TIMEOUT) timedOut = true;
          else if (err == ERROR_ACCESS_DENIED) accessDenied = true;
          // Never post a move fallback; a move sample may be coalesced away.
        }
        if (timedOut) {
          bool warnNow = false;
          {
            std::lock_guard<std::mutex> lock(mutex_);
            ++timeouts_;
            if (!timeoutWarned_.count(event.target)) {
              timeoutWarned_.insert(event.target);
              ++timeoutWarnings_;
              warnNow = true;
            }
          }
          if (warnNow)
            warning("game UI thread did not respond to forwarded mouse input within the timeout; discarding the delayed move sample");
        }
        if (!delivered && accessDenied)
          warning("game rejected forwarded mouse input; input compatibility is not guaranteed");
      } else {
        delivered = sendButtonEvent(event, isDown, isUp || isWheel);
        timedOut = false; // already counted by sendButtonEvent
        accessDenied = false;
      }
      if (isDown && !delivered) {
        std::lock_guard<std::mutex> lock(mutex_);
        if (button) suppressedButtons_[event.target] |= button;
        ++droppedDowns_;
        auto held = heldButtons_.find(event.target);
        if (held != heldButtons_.end() && held->second.gameRoot == event.gameRoot && held->second.processId == event.processId) {
          held->second.buttons &= ~button;
          if (!held->second.buttons) heldButtons_.erase(held);
        }
        continue;
      }
      if (button || isMove) {
        std::lock_guard<std::mutex> lock(mutex_);
        if (isDown) {
          if (delivered) {
            auto& held = heldButtons_[event.target];
            held.gameRoot = event.gameRoot; held.processId = event.processId;
            held.buttons |= button;
            held.lastClientPoint = event.lparam;
          }
        } else {
          const auto found = heldButtons_.find(event.target);
          if (found != heldButtons_.end() && found->second.gameRoot == event.gameRoot && found->second.processId == event.processId) {
            // WM_MOUSEMOVE/button lParams are client coordinates for this exact
            // recipient HWND; never replace this with wheel screen coordinates.
            found->second.lastClientPoint = event.lparam;
            if (button && isUp && delivered) {
              found->second.buttons &= ~button;
              if (!found->second.buttons) heldButtons_.erase(found);
            }
          }
        }
      }
    }
  }
  void rememberGameLocked(HWND gameRoot, DWORD processId) {
    const auto found = std::find_if(knownGames_.begin(), knownGames_.end(), [&](const auto& identity) {
      return identity.first == gameRoot && identity.second == processId;
    });
    if (found == knownGames_.end()) knownGames_.emplace_back(gameRoot, processId);
  }
  void pruneInvalidHeldTargetsLocked() {
    for (auto it = heldButtons_.begin(); it != heldButtons_.end();) {
      if (!windowBelongsToGame(it->first, it->second.gameRoot, it->second.processId))
        it = heldButtons_.erase(it);
      else ++it;
    }
    for (auto it = suppressedButtons_.begin(); it != suppressedButtons_.end();) {
      if (!IsWindow(it->first)) it = suppressedButtons_.erase(it); else ++it;
    }
    for (auto it = postedTargets_.begin(); it != postedTargets_.end();) {
      if (!IsWindow(*it)) it = postedTargets_.erase(it); else ++it;
    }
    for (auto it = timeoutWarned_.begin(); it != timeoutWarned_.end();) {
      if (!IsWindow(*it)) it = timeoutWarned_.erase(it); else ++it;
    }
  }
  void releaseGameTree(HWND gameRoot, DWORD processId) {
    const auto normalDeadline = std::chrono::steady_clock::now() + std::chrono::milliseconds(500);
    const auto cleanupDeadline = [&] {
      std::lock_guard<std::mutex> lock(mutex_);
      return selectCleanupDeadline(normalDeadline, shutdownDeadlineSet_, shutdownDeadline_);
    };
    auto targets = [&] {
      std::lock_guard<std::mutex> lock(mutex_);
      return heldTargetsForGame(heldButtons_, gameRoot, processId);
    }();
    for (HWND target : targets) {
      if (std::chrono::steady_clock::now() >= cleanupDeadline()) break;
      unsigned held{};
      LPARAM point{};
      {
        std::lock_guard<std::mutex> lock(mutex_);
        const auto found = heldButtons_.find(target);
        if (found == heldButtons_.end() || found->second.gameRoot != gameRoot || found->second.processId != processId) continue;
        held = found->second.buttons;
        point = heldClientPointForTarget(heldButtons_, target, gameRoot, processId);
      }
      if (!held) continue;
      if (!windowBelongsToGame(target, gameRoot, processId)) {
        std::lock_guard<std::mutex> lock(mutex_); heldButtons_.erase(target); continue;
      }
      auto releaseWithinDeadline = [&](UINT message, WPARAM keys, unsigned button) {
        const auto currentDeadline = cleanupDeadline();
        const auto remaining = std::chrono::duration_cast<std::chrono::milliseconds>(currentDeadline - std::chrono::steady_clock::now()).count();
        if (remaining <= 0) return;
        const UINT timeout = static_cast<UINT>((std::min)(20LL, remaining));
        releaseButton(target, gameRoot, processId, held, message, keys, point, button, timeout, true);
      };
      releaseWithinDeadline(WM_LBUTTONUP, 0, kLeft);
      releaseWithinDeadline(WM_RBUTTONUP, 0, kRight);
      releaseWithinDeadline(WM_MBUTTONUP, 0, kMiddle);
      releaseWithinDeadline(WM_XBUTTONUP, MAKEWPARAM(0, XBUTTON1), kX1);
      releaseWithinDeadline(WM_XBUTTONUP, MAKEWPARAM(0, XBUTTON2), kX2);
      if (std::chrono::steady_clock::now() >= cleanupDeadline()) break;
    }
    {
      std::lock_guard<std::mutex> lock(mutex_);
      const bool stillHeld = std::any_of(heldButtons_.begin(), heldButtons_.end(), [&](const auto& entry) {
        return entry.second.buttons && entry.second.gameRoot == gameRoot && entry.second.processId == processId;
      });
      if (stillHeld) warning("one or more mouse-button releases remain pending after bounded game-window cleanup");
      forgetGameWithoutHeldButtons(knownGames_, heldButtons_, gameRoot, processId);
    }
  }
  void releaseButton(HWND target, HWND gameRoot, DWORD processId, unsigned held, UINT message, WPARAM keys, LPARAM point,
      unsigned button, UINT timeoutMs = 50, bool postOnTimeout = false) {
    if (!(held & button) || !windowBelongsToGame(target, gameRoot, processId)) return;
    bool posted = false;
    {
      std::lock_guard<std::mutex> lock(mutex_);
      posted = postedTargets_.count(target) != 0;
    }
    DWORD_PTR ignored{};
    bool accepted = false;
    if (posted) {
      accepted = PostMessageW(target, message, keys, point) != FALSE;
    } else {
      accepted = SendMessageTimeoutW(target, message, keys, point, SMTO_ABORTIFHUNG | SMTO_BLOCK, timeoutMs, &ignored) != FALSE;
      if (!accepted && postOnTimeout && windowBelongsToGame(target, gameRoot, processId)) {
        accepted = PostMessageW(target, message, keys, point) != FALSE;
        if (accepted) { std::lock_guard<std::mutex> lock(mutex_); postedTargets_.insert(target); }
      }
    }
    if (accepted) {
      std::lock_guard<std::mutex> lock(mutex_);
      const auto found = heldButtons_.find(target);
      if (found != heldButtons_.end() && found->second.gameRoot == gameRoot && found->second.processId == processId) {
        found->second.buttons &= ~button;
        if (!found->second.buttons) heldButtons_.erase(found);
      }
    }
  }
  mutable std::mutex mutex_;
  std::condition_variable ready_;
  std::deque<MouseEvent> events_;
  std::unordered_map<HWND, HeldButtonsState> heldButtons_;
  std::vector<std::pair<HWND, DWORD>> knownGames_;
  std::unordered_map<HWND, unsigned> suppressedButtons_;
  std::unordered_set<HWND> postedTargets_;
  std::unordered_set<HWND> timeoutWarned_;
  SteadyTime shutdownDeadline_{};
  HWND activeReleaseRoot_{};
  DWORD activeReleasePid_{};
  size_t droppedMoves_{};
  size_t coalescedMoves_{};
  size_t droppedDowns_{};
  size_t suppressedUps_{};
  size_t timeouts_{};
  size_t timeoutWarnings_{};
  bool shutdownDeadlineSet_{};
  bool activeRelease_{};
  bool invalidIdentityWarned_{};
  bool moveOverflowReported_{};
  bool stopping_{};
  std::thread worker_;
};
MouseDispatcher g_mouseDispatcher;
#include "ArcPower.CursorTransform.h"

LONG mapInputAxis(LONG coordinate, UINT sourceExtent, LONG viewportExtent, UINT targetDpi, UINT outputDpi) {
  if (!sourceExtent || viewportExtent <= 0) return 0;
  const UINT safeOutputDpi = outputDpi ? outputDpi : 96;
  const UINT safeTargetDpi = targetDpi ? targetDpi : safeOutputDpi;
  const long long targetExtent = (static_cast<long long>(sourceExtent) * safeTargetDpi) / safeOutputDpi;
  if (targetExtent <= 0) return 0;
  // Same pixel-centre convention as ThumbnailPointerMap::sample, including the
  // target DPI conversion and clamp to a valid logical pixel.
  const long long centred = 2LL * coordinate + 1;
  const long long numerator = centred * sourceExtent * safeTargetDpi;
  const long long denominator = 2LL * viewportExtent * safeOutputDpi;
  const long long targetPixel = numerator / denominator;
  return static_cast<LONG>((std::clamp)(targetPixel, 0LL, targetExtent - 1));
}

HWND childInputTarget(HWND root, LPARAM rootClientPoint, LPARAM& childClientPoint) {
  POINT point{GET_X_LPARAM(rootClientPoint), GET_Y_LPARAM(rootClientPoint)};
  HWND target = root;
  for (;;) {
    HWND child = ChildWindowFromPointEx(target, point,
        CWP_SKIPINVISIBLE | CWP_SKIPDISABLED | CWP_SKIPTRANSPARENT);
    if (!child || child == target) break;
    POINT childPoint = point;
    SetLastError(ERROR_SUCCESS);
    if (MapWindowPoints(target, child, &childPoint, 1) == 0 && GetLastError() != ERROR_SUCCESS) break;
    target = child;
    point = childPoint;
  }
  childClientPoint = MAKELPARAM(static_cast<SHORT>(point.x), static_cast<SHORT>(point.y));
  return target;
}

// Combined ASR+AIS pointer mapping. Unwarped screen points are mapped through
// the visible image band and rejected outside it (or clamped for a captured
// release), matching ASR's ThumbnailPointerMap::toClient behavior. While the
// cursor transform is warped the game client position is the source of truth;
// the pointer must still sit inside the source client union arm (which may
// overlap a fit bar when the window is off-center), so a warped edge pointer is
// not lost and an escaped pointer is rejected instead of forwarding bogus
// coordinates.
bool combinedMapOverlayPoint(const RECT& viewport, const RECT& visible, const RECT& source,
    UINT sourceWidth, UINT sourceHeight, UINT outputDpi, UINT targetDpi,
    POINT screenPoint, bool warped, POINT warpedClient, bool clampPoint, POINT& client) {
  if (viewport.right <= viewport.left || viewport.bottom <= viewport.top || !sourceWidth || !sourceHeight)
    return false;
  const RECT& band = visible.right > visible.left && visible.bottom > visible.top ? visible : viewport;
  if (warped && (IsRectEmpty(&source) || PtInRect(&source, screenPoint))) {
    client = warpedClient;
    return true;
  }
  if (warped && !clampPoint) return false;
  POINT point = screenPoint;
  if (!PtInRect(&band, point)) {
    if (!clampPoint) return false;
    point.x = (std::clamp)(point.x, band.left, band.right - 1);
    point.y = (std::clamp)(point.y, band.top, band.bottom - 1);
  }
  const LONG x = point.x - viewport.left;
  const LONG y = point.y - viewport.top;
  client.x = mapInputAxis(x, sourceWidth, viewport.right - viewport.left, targetDpi, outputDpi);
  client.y = mapInputAxis(y, sourceHeight, viewport.bottom - viewport.top, targetDpi, outputDpi);
  return true;
}

bool mapOverlayPoint(HWND hwnd, LPARAM lparam, LPARAM& mapped, bool clampPoint = false, HWND* inputTarget = nullptr) {
  if (!g_mouse.game || g_mouse.viewport.right <= g_mouse.viewport.left || g_mouse.viewport.bottom <= g_mouse.viewport.top ||
      !g_mouse.sourceWidth || !g_mouse.sourceHeight) return false;
  POINT point{GET_X_LPARAM(lparam), GET_Y_LPARAM(lparam)};
  RECT client{};
  if (!GetClientRect(hwnd, &client)) return false;
  POINT origin{client.left, client.top};
  if (!ClientToScreen(hwnd, &origin)) return false;
  point.x += origin.x; point.y += origin.y;
  const UINT outputDpi = GetDpiForWindow(hwnd);
  const UINT targetDpi = GetDpiForWindow(g_mouse.game);
  const bool warped = g_cursorTransform.active();
  POINT actualScreen{};
  POINT actualClient{};
  if (warped) {
    if (!GetCursorPos(&actualScreen)) return false;
    actualClient = actualScreen;
    if (!ScreenToClient(g_mouse.game, &actualClient)) return false;
  }
  POINT clientPoint{};
  if (!combinedMapOverlayPoint(g_mouse.viewport, g_mouse.visible, g_mouse.source,
      g_mouse.sourceWidth, g_mouse.sourceHeight, outputDpi, targetDpi,
      warped ? actualScreen : point, warped, actualClient, clampPoint, clientPoint)) return false;
  const LONG clientX = clientPoint.x;
  const LONG clientY = clientPoint.y;
  mapped = MAKELPARAM(static_cast<SHORT>(clientX), static_cast<SHORT>(clientY));
  if (inputTarget) {
    LPARAM childPoint{};
    HWND target = childInputTarget(g_mouse.game, mapped, childPoint);
    // Keep a pressed gesture on its original recipient, matching normal
    // mouse capture when the pointer moves across child-window boundaries.
    if (g_mouse.buttons && g_mouse.inputTarget && IsWindow(g_mouse.inputTarget)) {
      POINT screenPoint{clientX, clientY};
      ClientToScreen(g_mouse.game, &screenPoint);
      ScreenToClient(g_mouse.inputTarget, &screenPoint);
      childPoint = MAKELPARAM(static_cast<SHORT>(screenPoint.x), static_cast<SHORT>(screenPoint.y));
      target = g_mouse.inputTarget;
    }
    *inputTarget = target;
    mapped = childPoint;
  }
  return true;
}

bool mapOverlayMouseEvent(HWND overlay, UINT message, WPARAM wparam, LPARAM lparam, bool clampPoint, MouseEvent& event) {
  if (!g_mouse.game || !IsWindow(g_mouse.game)) return false;
  LPARAM mapped{};
  HWND target = g_mouse.game;
  if (message == WM_MOUSEWHEEL || message == WM_MOUSEHWHEEL) {
    POINT p{GET_X_LPARAM(lparam), GET_Y_LPARAM(lparam)};
    ScreenToClient(overlay, &p);
    mapped = MAKELPARAM(static_cast<SHORT>(p.x), static_cast<SHORT>(p.y));
    if (!mapOverlayPoint(overlay, mapped, mapped, clampPoint, &target)) return false;
    POINT targetPoint{GET_X_LPARAM(mapped), GET_Y_LPARAM(mapped)};
    ClientToScreen(target, &targetPoint);
    mapped = MAKELPARAM(static_cast<SHORT>(targetPoint.x), static_cast<SHORT>(targetPoint.y));
  } else if (!mapOverlayPoint(overlay, lparam, mapped, clampPoint, &target)) {
    return false;
  }
  event = MouseEvent{target, message, wparam, mapped, false, g_mouse.game, g_mouse.gamePid};
  return true;
}

void forwardMouse(HWND overlay, UINT message, WPARAM wparam, LPARAM lparam, bool clampPoint = false) {
  MouseEvent event{};
  if (!mapOverlayMouseEvent(overlay, message, wparam, lparam, clampPoint, event)) return;
  g_mouseDispatcher.enqueue(event);
}

// Defined after ArcPower.ThumbnailAsr.h is included; clearMouseForwarding is
// the teardown path and resets combined gesture state without emitting extra
// releases (the dispatcher's clearAndRelease performs the existing release).
void resetCombinedOverlayGesture();

void clearMouseForwarding(HWND overlay) {
  if (!overlay) return;
  resetCombinedOverlayGesture();
  g_mouse.buttons = 0;
  g_mouseDispatcher.clearAndRelease(g_mouse.game, g_mouse.gamePid);
  g_mouse.inputTarget = nullptr;
  if (GetCapture() == overlay) ReleaseCapture();
  g_mouse.game = nullptr; g_mouse.viewport = {}; g_mouse.visible = {}; g_mouse.source = {};
  g_mouse.sourceWidth = g_mouse.sourceHeight = 0;
  g_mouse.gamePid = 0;
}

#include "ArcPower.ThumbnailAsr.h"

// Combined ASR+AIS overlay button state. It reuses the unchanged
// ThumbnailGesture state machine from ThumbnailAsr.h (same press-point latch,
// drag release point, original-recipient retention and ASR-style
// pre-reconcile) and mirrors held button bits / inputTarget into MouseForwardState.
// Only the combined route populates g_mouse geometry; AIS-only leaves it null
// and never reaches the wrapper.
class CombinedOverlayMouse {
 public:
  bool held() const { return gesture_.recipient() != nullptr; }
  void reset() { gesture_ = {}; }
  // ASR-style pre-reconcile before a button message when a gesture is held:
  // an up marks its key present (so it matches), a new down marks it absent
  // (flushing a missed earlier up).
  template <class Emit>
  void preReconcileForButton(UINT message, WPARAM wparam, HWND overlay, Emit emit) {
    if (!held()) return;
    const auto* edge = buttonEdge(message, wparam);
    WPARAM state = LOWORD(wparam);
    if (edge) state = message == edge->up ? state | edge->key : state & ~WPARAM(edge->key);
    reconcileKeys(state, overlay, emit);
  }
  template <class Emit>
  void reconcileKeys(WPARAM keys, HWND overlay, Emit emit) {
    gesture_.reconcile(keys, [&](MouseEvent up) { emitUp(up, overlay, emit); });
  }
  template <class Emit>
  void emitHeldButtonUp(unsigned button, HWND overlay, Emit emit) {
    if (!(g_mouse.buttons & button)) return;
    reconcileKeys(keysForButtons(g_mouse.buttons & ~button), overlay, emit);
  }
  template <class Emit>
  void captureLost(HWND overlay, Emit emit) {
    reconcileKeys(0, overlay, emit);
    gesture_ = {};
    g_mouse.buttons = 0;
    g_mouse.inputTarget = nullptr;
  }
  bool record(MouseEvent& event, bool wantsDouble, HWND overlay) {
    const bool wasHeld = held();
    if (!gesture_.record(event, wantsDouble)) return false;
    const auto* edge = buttonEdge(event.message, event.wparam);
    if (edge) {
      if (event.message == edge->up) {
        g_mouse.buttons &= ~edge->bit;
        if (!gesture_.recipient()) g_mouse.inputTarget = nullptr;
        if (wasHeld && !gesture_.recipient() && overlay && GetCapture() == overlay) ReleaseCapture();
      } else {
        g_mouse.buttons |= edge->bit;
        g_mouse.inputTarget = event.target;
        if (!wasHeld && gesture_.recipient() && overlay && GetCapture() != overlay) SetCapture(overlay);
      }
    }
    return true;
  }
  template <class Emit>
  bool recordAndDeliver(MouseEvent& event, bool wantsDouble, HWND overlay, Emit emit) {
    if (!record(event, wantsDouble, overlay)) return false;
    emit(event);
    return true;
  }
 private:
  static WPARAM keysForButtons(unsigned bits) {
    WPARAM keys{};
    for (const auto& b : kButtonMessages) if (bits & b.bit) keys |= b.key;
    return keys;
  }
  template <class Emit>
  void emitUp(const MouseEvent& up, HWND overlay, Emit& emit) {
    emit(up);
    const auto* edge = buttonEdge(up.message, up.wparam);
    if (edge) g_mouse.buttons &= ~edge->bit;
    if (!gesture_.recipient()) g_mouse.inputTarget = nullptr;
    if (!g_mouse.buttons && overlay && GetCapture() == overlay) ReleaseCapture();
  }
  ThumbnailGesture gesture_;
};
CombinedOverlayMouse g_combinedOverlayMouse;

void resetCombinedOverlayGesture() { g_combinedOverlayMouse.reset(); }

void enqueueCombinedOverlayEvent(const MouseEvent& event) { g_mouseDispatcher.enqueue(event); }

// Physical button keys with the SM_SWAPBUTTON left/right rule shared by the
// ASR-only route and the combined tick.
WPARAM sampledButtonKeys() {
  WPARAM pressed{};
  const bool swapped = GetSystemMetrics(SM_SWAPBUTTON) != 0;
  for (const auto& b : kButtonMessages) {
    UINT vk = b.vk;
    if (swapped && b.bit == kLeft) vk = VK_RBUTTON;
    if (swapped && b.bit == kRight) vk = VK_LBUTTON;
    if (GetAsyncKeyState(vk) & 0x8000) pressed |= b.key;
  }
  return pressed;
}

// Once per main-loop tick while combined geometry is active: flush misses for
// physical buttons no longer held, emitting each held gesture's matching up to
// its original recipient. A second reconcile with the same state emits nothing.
void reconcileCombinedOverlayGestures(HWND overlay) {
  if (!g_mouse.game) return;
  g_combinedOverlayMouse.reconcileKeys(sampledButtonKeys(), overlay,
      [](const MouseEvent& up) { g_mouseDispatcher.enqueue(up); });
}

// WM_CAPTURECHANGED on the combined route: emit one matching up per held
// gesture and clear only gesture/button/inputTarget state; g_mouse geometry is
// retained until teardown (destroyOverlay).
void combinedOverlayCaptureLost(HWND overlay) {
  g_combinedOverlayMouse.captureLost(overlay,
      [](const MouseEvent& up) { g_mouseDispatcher.enqueue(up); });
}

template <class F> struct ScopeExit {
  F function;
  ~ScopeExit() noexcept { function(); }
};

// ------------------------------------------------ combined ASR+AIS cursor host
// SCALE <pid> <creation> 1 <pct> is the combined route: WGC capture plus the
// interactive upscaling overlay. Its cursor policy reuses the same
// ThumbnailAsr.h three-mode authority (Sprite / Hidden / VisibleFallback), arm
// snapshot, host commit and hidden detector as the ASR-only DWM route; the DWM
// route's own host window and pointer-warp code are unchanged.
constexpr unsigned kCombinedHiddenPollMs = 50;

// Hidden signal (E33): game-thread capture is primary; a clipped cursor is
// secondary. Same predicate as the ASR-only route; sampled at most every 50 ms
// with two-consecutive-poll hysteresis.
bool combinedHiddenSignalRaw(HWND game) {
  if (!game) return false;
  bool captureKnown = false, captureHeld = false;
  const DWORD thread = GetWindowThreadProcessId(game, nullptr);
  if (thread) {
    GUITHREADINFO info{sizeof(info)};
    if (GetGUIThreadInfo(thread, &info)) {
      captureKnown = true;
      captureHeld = info.hwndCapture == game;
    }
  }
  RECT clip{};
  const bool clipKnown = GetClipCursor(&clip) != FALSE;
  const int vx = GetSystemMetrics(SM_XVIRTUALSCREEN), vy = GetSystemMetrics(SM_YVIRTUALSCREEN);
  const RECT fullScreen{vx, vy, vx + GetSystemMetrics(SM_CXVIRTUALSCREEN),
                        vy + GetSystemMetrics(SM_CYVIRTUALSCREEN)};
  return thumbnailHiddenSignal(captureKnown, captureHeld, clipKnown, clip, fullScreen);
}

HCURSOR combinedFallbackShape(const ThumbnailArmSnapshot& snapshot, HCURSOR arrow) {
  if (snapshot.shape) return snapshot.shape;
  return arrow ? arrow : LoadCursorW(nullptr, MAKEINTRESOURCEW(32512));
}

// The combined host's cursor decision: the 1x1 transparent blank iff the
// displayed frame needs one and it was permitted after a successful draw (or is
// Hidden), else the snapshot/explicit arrow fallback. Never nullptr.
HCURSOR combinedDesiredCursor(ThumbnailCursorFrame frame, bool blankPermitted, HCURSOR blank, HCURSOR fallback) {
  if (frame.blank() && blankPermitted && blank) return blank;
  return fallback ? fallback : LoadCursorW(nullptr, MAKEINTRESOURCEW(32512));
}

class CombinedAsrCursor {
  using Clock = std::chrono::steady_clock;
 public:
  enum class TickResult { Inactive, Active, RoutingFailed };
  struct Context {
    HWND game{};
    DWORD pid{};
    RECT client{};
    ThumbnailPointerMap map{};
  };
  // Probe-only transform/draw seam: lets the tick-path probe exercise the same
  // tick wiring without a foreground game window, LL hook or display warp.
  // Inert on the product path (tick() passes nullptr).
  struct TickProbe {
    bool transformActive{};
    bool drawOk{true};
    bool armOk{true};
    HWND askTarget{};
    unsigned captureWithShapeCalls{};
    unsigned captureWithoutShapeCalls{};
    unsigned armCalls{};
    unsigned drawCalls{};
  };
 private:
  bool prepared_{};
  Context context_{};
  ThumbnailArmSnapshot snapshot_{};
  ThumbnailCursorAuthority authority_{};
  ThumbnailCursorDisplay display_{};
  ThumbnailHiddenDetector hiddenDetector_{};
  bool hiddenStable_{};
  Clock::time_point nextHiddenSample_{};
  ThumbnailCursorAsker asker_;
  unsigned long long appliedObservationRevision_{};
  HWND askTarget_{};
  LPARAM askDetail_{MAKELPARAM(HTCLIENT, WM_MOUSEMOVE)};
  bool askWarped_{};
  ThumbnailCursorAskCache askCache_{};
  Clock::time_point askComputedAt_{};
  bool askCacheValid_{};
  bool blankPermitted_{};
  // The asker worker publishes a synthetic FALSE before any target is set.
  // Absorb that first publication as a baseline and only ever resolve the
  // combined authority from real target answers (see tick()).
  bool askerBaselineReady_{};
  HCURSOR arrow_{};
  HCURSOR blank_{};
  HCURSOR blankAlt_{};
  Clock::time_point nextWarning_{};
  // Last desired host cursor / release outcome, exposed for the tick-path probe
  // to assert the combined path never passes nullptr to SetCursor.
  HCURSOR lastDesiredCursor_{};
  ThumbnailCursorRelease lastRelease_{};
  bool nonClientSetCursorCalled_{};
  LRESULT nonClientSetCursorResult_{};

  void ensureHandles() {
    if (!arrow_) arrow_ = LoadCursorW(nullptr, MAKEINTRESOURCEW(32512));
    if (!blank_) blank_ = thumbnailBlankCursor();
    if (!blankAlt_) blankAlt_ = thumbnailBlankCursorAlt();
  }
  void warn(const char* message) {
    const auto now = Clock::now();
    if (now >= nextWarning_) {
      warning(message);
      nextWarning_ = now + std::chrono::seconds(5);
    }
  }
  HCURSOR visibleFallbackShape() const {
    return combinedFallbackShape(snapshot_, arrow_);
  }
  void setHostCursor(HCURSOR desired) {
    if (!desired) desired = visibleFallbackShape();
    if (!desired) desired = LoadCursorW(nullptr, MAKEINTRESOURCEW(32512));
    lastDesiredCursor_ = desired;
    if (desired) thumbnailApplyHostCursor(desired, blank_, blankAlt_, arrow_);
  }
  ThumbnailCursorRelease releaseHostCursorForStop() {
    const HCURSOR restore = thumbnailSnapshotRestoreShape(snapshot_, arrow_);
    lastRelease_ = thumbnailReleaseHostCursor(blank_, blankAlt_, restore, arrow_, snapshot_.shape, snapshot_.source);
    return lastRelease_;
  }
  void applyDrawnCursor() {
    const ThumbnailHostCommit commit = thumbnailHostCommit(display_.frame(), display_.shape(), blank_, true);
    if (commit.installBlank && blank_) {
      setHostCursor(blank_);
      blankPermitted_ = commit.permit;
      asker_.setPermit(commit.permit);
      return;
    }
    blankPermitted_ = false;
    asker_.setPermit(false);
    setHostCursor(visibleFallbackShape());
  }
  // Sprite conversion/draw failures are non-fatal after routing is armed: show
  // the visible fallback (no sprite, no blank, snapshot/explicit arrow), keep
  // warp/routing alive, and log at a bounded rate. Never teardown the overlay.
  void spriteDrawFailed() {
    display_.downgrade();
    blankPermitted_ = false;
    asker_.setPermit(false);
    setHostCursor(visibleFallbackShape());
    warn("scaled cursor sprite could not be drawn; keeping input routing without the enlarged cursor");
  }
  HWND cursorAskTarget(const POINT& pointer) const {
    if (!context_.game || context_.game != GetForegroundWindow()) return nullptr;
    // Keep a pressed gesture on its original child recipient, matching the
    // ASR route's gesture recipient and normal mouse capture.
    if (g_mouse.buttons && g_mouse.inputTarget &&
        windowBelongsToGame(g_mouse.inputTarget, context_.game, context_.pid))
      return g_mouse.inputTarget;
    POINT client{};
    if (g_cursorTransform.active()) {
      client = pointer;
      if (!ScreenToClient(context_.game, &client)) return nullptr;
    } else if (!context_.map.toClient(pointer, client)) {
      return nullptr;
    }
    LPARAM unused{};
    const HWND target = childInputTarget(context_.game, MAKELPARAM(client.x, client.y), unused);
    return windowBelongsToGame(target, context_.game, context_.pid) ? target : nullptr;
  }
  void refreshAskTarget(const Clock::time_point now, bool force, HWND probeTarget = nullptr) {
    // Wait until the worker's synthetic pre-target publication has been
    // absorbed before establishing any real target ask.
    if (!askerBaselineReady_) return;
    POINT pointer{};
    const bool pointerKnown = probeTarget ? false : GetCursorPos(&pointer) != FALSE;
    ThumbnailCursorAskCache current{};
    current.pointer = pointer;
    current.pointerKnown = pointerKnown;
    current.hiddenStable = hiddenStable_;
    current.gestureRecipient = g_mouse.buttons ? g_mouse.inputTarget : nullptr;
    current.foreground = GetForegroundWindow();
    current.source = probeTarget ? probeTarget : context_.game;
    current.warped = probeTarget ? true : g_cursorTransform.active();
    const long long elapsed =
        std::chrono::duration_cast<std::chrono::milliseconds>(now - askComputedAt_).count();
    if (!force && !thumbnailCursorAskTargetDue(current, askCache_, askCacheValid_, elapsed)) return;
    const HWND target = probeTarget ? probeTarget : (pointerKnown ? cursorAskTarget(pointer) : nullptr);
    const LPARAM detail = MAKELPARAM(HTCLIENT, WM_MOUSEMOVE);
    const bool changed = target != askTarget_ || detail != askDetail_ ||
        current.warped != askWarped_ || !appliedObservationRevision_;
    askTarget_ = target;
    askDetail_ = detail;
    askWarped_ = current.warped;
    askCache_ = current;
    askCacheValid_ = true;
    askComputedAt_ = now;
    if (changed && asker_.started()) {
      asker_.setTarget(target, detail);
      if (target) asker_.requestAsk();
    }
  }
 public:
  CombinedAsrCursor() = default;
  CombinedAsrCursor(const CombinedAsrCursor&) = delete;
  CombinedAsrCursor& operator=(const CombinedAsrCursor&) = delete;
  ~CombinedAsrCursor() { release(); }

  bool prepared() const { return prepared_; }
  bool blankPermitted() const { return blankPermitted_; }
  HCURSOR blankHandle() const { return blank_; }
  HCURSOR blankAltHandle() const { return blankAlt_; }
  HCURSOR arrowHandle() const { return arrow_; }
  HCURSOR fallbackHandle() const { return visibleFallbackShape(); }
  HCURSOR lastDesiredCursor() const { return lastDesiredCursor_; }
  ThumbnailCursorRelease lastRelease() const { return lastRelease_; }
  bool nonClientSetCursorCalled() const { return nonClientSetCursorCalled_; }
  LRESULT nonClientSetCursorResult() const { return nonClientSetCursorResult_; }
  ThumbnailCursorFrame displayFrame() const { return display_.frame(); }
  ThumbnailArmSnapshot snapshotForProbe() const { return snapshot_; }

  // Capture the arm snapshot BEFORE overlay creation/show. Visible+copyable
  // supplies the shape; hidden/no-handle/copy failure falls back to explicit
  // IDC_ARROW. The snapshot never supplies a Hidden state.
  void prepare(HWND game, DWORD pid, const RECT& client, const ThumbnailPointerMap& map) {
    release();
    ensureHandles();
    context_.game = game;
    context_.pid = pid;
    context_.client = client;
    context_.map = map;
    thumbnailDestroyArmSnapshot(snapshot_);
    snapshot_ = thumbnailCaptureArmSnapshot(blank_, arrow_);
    authority_.clear();
    display_ = {};
    hiddenDetector_.reset();
    hiddenStable_ = false;
    nextHiddenSample_ = Clock::now();
    asker_.setPermit(false);
    appliedObservationRevision_ = 0;
    askTarget_ = nullptr;
    askDetail_ = MAKELPARAM(HTCLIENT, WM_MOUSEMOVE);
    askWarped_ = false;
    askCache_ = {};
    askComputedAt_ = {};
    askCacheValid_ = false;
    blankPermitted_ = false;
    askerBaselineReady_ = false;
    lastDesiredCursor_ = nullptr;
    lastRelease_ = {};
    nonClientSetCursorCalled_ = false;
    nonClientSetCursorResult_ = 0;
    asker_.start(blank_, blankAlt_);
    prepared_ = true;
  }
  void updateGeometry(const ThumbnailPointerMap& map, const RECT& client) {
    if (!prepared_) return;
    context_.map = map;
    context_.client = client;
  }
  // Stop/Alt-Tab/foreground-loss/overlay-hide/failure teardown: stop the
  // asker, release the blank/snapshot and restore the native cursor before the
  // caller stops the pointer transform or destroys the overlay.
  void release() {
    if (!prepared_ && !asker_.started() && !snapshot_.shape) return;
    asker_.setPermit(false);
    blankPermitted_ = false;
    asker_.stop();
    ensureHandles();
    lastRelease_ = thumbnailReleaseArmSnapshot(snapshot_, blank_, blankAlt_, arrow_);
    authority_.clear();
    display_ = {};
    hiddenDetector_.reset();
    hiddenStable_ = false;
    nextHiddenSample_ = {};
    appliedObservationRevision_ = 0;
    askTarget_ = nullptr;
    askDetail_ = MAKELPARAM(HTCLIENT, WM_MOUSEMOVE);
    askWarped_ = false;
    askCache_ = {};
    askComputedAt_ = {};
    askCacheValid_ = false;
    askerBaselineReady_ = false;
    context_ = {};
    prepared_ = false;
  }
  // WM_SETCURSOR for the combined overlay. HTCLIENT re-asserts the displayed
  // frame through thumbnailApplyHostCursor and never calls SetCursor(nullptr);
  // non-HTCLIENT releases our blank/snapshot and defers to DefWindowProcW.
  bool handleSetCursor(HWND hwnd, UINT message, WPARAM wparam, LPARAM lparam, LRESULT& out) {
    if (!prepared_) return false;
    if (LOWORD(lparam) == HTCLIENT) {
      setHostCursor(combinedDesiredCursor(display_.frame(), blankPermitted_, blank_, visibleFallbackShape()));
      out = TRUE;
      return true;
    }
    releaseHostCursorForStop();
    out = DefWindowProcW(hwnd, message, reinterpret_cast<WPARAM>(hwnd), lparam);
    nonClientSetCursorCalled_ = true;
    nonClientSetCursorResult_ = out;
    return true;
  }
  // Per-tick combined cursor update: hidden poll, asker observation, held
  // latch, arm routing without requiring a shape, draw sprite, commit blank or
  // visible fallback. Called on every SCALE loop tick (including continue paths).
  TickResult tick(HWND overlay) { return tickImpl(overlay, nullptr); }
  // Probe entry point: same tick wiring, with the cursor-transform arm/draw
  // steps driven by the caller-supplied outcomes instead of OS hook/warp.
  TickResult tickForProbe(HWND overlay, TickProbe& probe) { return tickImpl(overlay, &probe); }
 private:
  TickResult tickImpl(HWND overlay, TickProbe* probe) {
    if (!prepared_ || !overlay || !IsWindow(overlay)) return TickResult::Inactive;
    const auto now = Clock::now();
    if (now >= nextHiddenSample_) {
      // Hidden poll scheduled at a 50 ms cadence (wall-clock interval also
      // includes the SCALE loop wait); two consecutive samples are required.
      nextHiddenSample_ = now + std::chrono::milliseconds(kCombinedHiddenPollMs);
      const bool before = hiddenStable_;
      hiddenStable_ = hiddenDetector_.observe(combinedHiddenSignalRaw(context_.game));
      if (hiddenStable_ != before && asker_.started()) asker_.requestAsk();
    }
    if (asker_.started()) {
      const ThumbnailCursorAsker::Observation observation = asker_.latestObservation();
      if (!askerBaselineReady_) {
        // The worker publishes a synthetic FALSE when no target is set. Absorb
        // that first publication; it must never resolve the combined authority
        // (initial state remains VisibleFallback until a real target answers).
        if (observation.revision > 0) {
          askerBaselineReady_ = true;
          appliedObservationRevision_ = observation.revision;
        }
      } else if (askTarget_ != nullptr && observation.revision &&
          observation.revision != appliedObservationRevision_) {
        appliedObservationRevision_ = observation.revision;
        const ThumbnailCursorSample filtered = thumbnailHostSample(observation.sample, blank_,
            blankAlt_, snapshot_.shape, snapshot_.source, arrow_);
        authority_.observe(observation.answer, filtered);
      } else if (askTarget_ == nullptr && observation.revision &&
          observation.revision != appliedObservationRevision_) {
        // No real ask target: drop any null-target publication and advance the
        // applied revision so it cannot be replayed once a target is set.
        appliedObservationRevision_ = observation.revision;
      }
    }
    const WPARAM pressed = sampledButtonKeys();
    const bool hold = pressed != 0 || g_mouse.buttons != 0 || (probe == nullptr && GetCapture() == overlay);
    HCURSOR authorityShape{};
    const ThumbnailCursorFrame authorityFrame = authority_.frame(snapshot_.shape, hiddenStable_, authorityShape);
    display_.update(authorityFrame, authorityShape, hold);
    const bool sprite = display_.frame().sprite;
    const HCURSOR shape = sprite ? display_.shape() : nullptr;
    const bool armed = probe ? probe->transformActive
        : g_cursorTransform.active() && g_cursorTransform.matches(overlay,
            context_.game, context_.pid, context_.client, context_.map.image, context_.map.visible);
    if (!armed) {
      if (probe) {
        if (sprite && shape) ++probe->captureWithShapeCalls;
        else ++probe->captureWithoutShapeCalls;
        if (!probe->armOk) {
          warn("scaled cursor transform could not start; stopping the selected window overlay");
          return TickResult::RoutingFailed;
        }
        ++probe->armCalls;
        probe->transformActive = true;
      } else {
        g_cursorTransform.stop();
        bool captured = sprite && shape ? g_cursorTransform.captureCursor(shape)
            : g_cursorTransform.captureCursorWithoutShape();
        if (!captured) captured = g_cursorTransform.captureCursorWithoutShape();
        if (!captured) {
          warn("could not capture the game cursor; stopping the selected window overlay");
          return TickResult::RoutingFailed;
        }
        if (!g_cursorTransform.arm(overlay, context_.game, context_.pid, context_.client,
                context_.map.image, context_.map.visible, CursorTransform::RestoreMode::Asr)) {
          warn("scaled cursor transform could not start; stopping the selected window overlay");
          return TickResult::RoutingFailed;
        }
      }
    }
    if (sprite && !shape) {
      spriteDrawFailed();
    } else {
      if (probe) ++probe->drawCalls;
      const bool drawn = probe ? probe->drawOk : g_cursorTransform.drawSprite(shape, sprite);
      if (!drawn) spriteDrawFailed();
      else applyDrawnCursor();
    }
    refreshAskTarget(now, false, probe ? probe->askTarget : nullptr);
    return TickResult::Active;
  }
};

CombinedAsrCursor g_combinedAsrCursor;

void error(const std::string& text) {
  std::lock_guard<std::mutex> lock(g_outputMutex);
  std::cerr << "ERROR " << text << std::endl;
}

void warning(const std::string& text) {
  std::lock_guard<std::mutex> lock(g_outputMutex);
  std::cerr << "WARN " << text << std::endl;
}

bool environmentFlagEnabled(const wchar_t* name) {
  wchar_t value[2]{};
  return GetEnvironmentVariableW(name, value, 2) == 1 && value[0] == L'1';
}

// The timestamp prefix is a CLI-only diagnostic. The environment is
// intentionally not consulted: this process is launched by the app with the
// app's environment, and a managed launch must not be able to poison the
// READY/ACTIVE/IDLE protocol records.
bool timestampPrefixEnabled(bool cliFlag) { return cliFlag; }

std::string formatLogTimestamp(const SYSTEMTIME& wall, unsigned long long monotonicMs) {
  char text[40]{};
  std::snprintf(text, sizeof(text), "[%02u:%02u:%02u.%03u +%llums] ",
      wall.wHour, wall.wMinute, wall.wSecond, wall.wMilliseconds, monotonicMs);
  return text;
}

// Pure form so --probe-log-timestamp can pin both the enabled and the
// byte-identical disabled output without a clock or a device.
std::string statusText(const std::string& text, bool timestamps, const SYSTEMTIME& wall, unsigned long long monotonicMs) {
  return timestamps ? formatLogTimestamp(wall, monotonicMs) + text : text;
}

unsigned long long logMonotonicMs() {
  static const double frequency = [] { LARGE_INTEGER value{}; QueryPerformanceFrequency(&value); return static_cast<double>(value.QuadPart); }();
  LARGE_INTEGER now{};
  QueryPerformanceCounter(&now);
  return static_cast<unsigned long long>((now.QuadPart - g_logStartQpc) * 1000.0 / frequency);
}

void statusLine(const std::string& text) {
  std::lock_guard<std::mutex> lock(g_outputMutex);
  if (!g_logTimestampsEnabled) { std::cout << text << std::endl; return; }
  SYSTEMTIME wall{};
  GetLocalTime(&wall);
  std::cout << statusText(text, true, wall, logMonotonicMs()) << std::endl;
}

std::string formatFixed(double value, int decimals) {
  std::ostringstream text;
  text.setf(std::ios::fixed);
  text.precision(decimals);
  text << value;
  return text.str();
}

std::string formatHex(HRESULT hr) {
  char text[16]{};
  std::snprintf(text, sizeof(text), "0x%08lX", static_cast<unsigned long>(hr));
  return text;
}

// --------------------------------------------------------------- presenter selection
// Two presenters share the same window class and render path:
//   flip   - WS_EX_NOREDIRECTIONBITMAP HWND with a FLIP_DISCARD HWND swap chain.
//   legacy - the composed/legacy presenter the product shipped with.
// Selection is pure so --probe-presenter-selection can pin it without a device.
enum class PresenterPreference { Auto, Flip, Legacy };
enum class PresenterPath { Legacy, Flip };

constexpr char kPresenterFlipLine[] =
    "INFO PRESENTER path=flip-discard-hwnd buffers=2 latency=2 syncInterval=0 waitable=true layered=false";
constexpr char kPresenterReasonAutoLegacy[] = "auto-legacy-default";
constexpr char kPresenterReasonRequested[] = "legacy-requested";
constexpr char kPresenterReasonCreate[] = "flip-create-failed";
constexpr char kPresenterReasonLatency[] = "flip-latency-mismatch";
constexpr char kPresenterReasonTargets[] = "flip-rtv-failed";

bool parsePresenterPreference(std::string_view text, PresenterPreference& preference) {
  if (text == "auto") { preference = PresenterPreference::Auto; return true; }
  if (text == "flip") { preference = PresenterPreference::Flip; return true; }
  if (text == "legacy") { preference = PresenterPreference::Legacy; return true; }
  return false;
}

// The environment may only select the shipped presenter. Flip is a CLI-only
// diagnostic and must never be reachable from an inherited environment.
bool parsePresenterEnvironment(std::string_view text, PresenterPreference& preference) {
  if (text == "auto") { preference = PresenterPreference::Auto; return true; }
  if (text == "legacy") { preference = PresenterPreference::Legacy; return true; }
  return false;
}

struct PresenterChoice {
  PresenterPreference preference{PresenterPreference::Auto};
  const char* source{"default"};
  bool valid{true};
};

// Precedence: CLI flag, then ARC_POWER_PRESENTER, then the default auto. The
// CLI is the only source that may request the diagnostic flip presenter.
PresenterChoice presenterChoice(std::string_view cliValue, bool cliPresent,
    std::string_view envValue, bool envPresent) {
  PresenterChoice choice;
  if (cliPresent) {
    choice.source = "cli";
    if (!parsePresenterPreference(cliValue, choice.preference)) choice.valid = false;
    return choice;
  }
  if (envPresent) {
    choice.source = "env";
    if (!parsePresenterEnvironment(envValue, choice.preference)) choice.valid = false;
    return choice;
  }
  return choice;
}

struct PresenterDecision {
  PresenterPath path{PresenterPath::Legacy};
  const char* reason{kPresenterReasonRequested};
  bool fallback{};  // reserved: no production path degrades after choosing flip
  bool fatal{};     // an explicit flip request could not be honoured
};

// The default and legacy both ship the legacy composed presenter. Auto never
// probes flip: a flip attempt happens only for an explicit
// PresenterPreference::Flip, so no default, environment or fallback path can
// reach it.
bool presenterRequiresFlip(PresenterPreference preference) {
  return preference == PresenterPreference::Flip;
}

PresenterDecision decidePresenter(PresenterPreference preference, HRESULT flipHr, const char* flipFailureReason) {
  if (presenterRequiresFlip(preference)) {
    if (SUCCEEDED(flipHr))
      return PresenterDecision{PresenterPath::Flip, "flip-discard-hwnd", false, false};
    return PresenterDecision{PresenterPath::Flip, flipFailureReason, false, true};
  }
  return PresenterDecision{PresenterPath::Legacy,
      preference == PresenterPreference::Auto ? kPresenterReasonAutoLegacy : kPresenterReasonRequested,
      false, false};
}

// Shared by the command line parser and the device-free probes: --name=value.
bool probeValue(std::wstring_view argument, std::wstring_view name, std::wstring_view& value) {
  if (argument.size() <= name.size() || argument.substr(0, name.size()) != name) return false;
  value = argument.substr(name.size());
  return true;
}

// --------------------------------------------------------------- capture selection
// The SCALE (AIS) path is window-scoped and takes frames only from
// Windows.Graphics.Capture. Desktop Duplication (dda) is the legacy SET route
// and is refused for SCALE: it starves the game's presentation path and has
// reproduced a GPU crash on Intel Arc (docs/sharpening-dda-diagnostics-2026-12-09.md).
// Selection is pure so --probe-presenter-selection can pin it without a device
// or a capture session.
enum class CapturePreference { Auto, Wgc, Dda };
// None is a diagnostic cell that starts no capture at all (overlay-only).
enum class CaptureRoute { None, Wgc, Dda };
// Which product route the command in hand would take frames from.
enum class CaptureContext { ScaleWindow, LegacySet };

constexpr char kCaptureReasonRequested[] = "requested";
constexpr char kCaptureReasonAutoScale[] = "auto-scale-window-capture";
constexpr char kCaptureReasonLegacyDefault[] = "legacy-set-desktop-duplication";
constexpr char kCaptureReasonLegacyFallback[] = "legacy-set-has-no-window-capture";
constexpr char kCaptureReasonScaleDdaRefused[] = "scale-desktop-duplication-refused";
// Reported once per run when a SCALE command asked for Desktop Duplication.
// Visible on stderr because a silent fallback is how the crash was reached.
constexpr char kCaptureScaleDdaRefusalWarning[] =
    "CAPTURE requested=dda applied=wgc reason=scale-desktop-duplication-refused; "
    "Desktop Duplication is disabled for window scaling because it starves the game's "
    "presentation path and has reproduced a GPU crash on Intel Arc; window capture will be used instead";

bool parseCapturePreference(std::string_view text, CapturePreference& preference) {
  if (text == "auto") { preference = CapturePreference::Auto; return true; }
  if (text == "wgc") { preference = CapturePreference::Wgc; return true; }
  if (text == "dda") { preference = CapturePreference::Dda; return true; }
  return false;
}

struct CaptureChoice {
  CapturePreference preference{CapturePreference::Auto};
  const char* source{"default"};
  bool valid{true};
};

// Precedence: CLI flag, then ARC_POWER_CAPTURE, then the default (auto). An
// unknown value is not fatal: the caller reports it and auto applies.
CaptureChoice captureChoice(std::string_view cliValue, bool cliPresent,
    std::string_view envValue, bool envPresent) {
  CaptureChoice choice;
  if (cliPresent) {
    choice.source = "cli";
    if (!parseCapturePreference(cliValue, choice.preference)) choice.valid = false;
    return choice;
  }
  if (envPresent) {
    choice.source = "env";
    if (!parseCapturePreference(envValue, choice.preference)) choice.valid = false;
    return choice;
  }
  return choice;
}

struct CaptureDecision {
  CaptureRoute route{CaptureRoute::Wgc};
  CapturePreference requested{CapturePreference::Auto};
  const char* reason{kCaptureReasonRequested};
  bool fallback{};  // the requested route could not be honoured
};

// The single resolver for the capture route. Desktop Duplication is refused for
// SCALE: it starves the game's presentation path and has reproduced a GPU crash
// on Intel Arc. The refusal lives here, not in a caller, so no code path can
// select DDA for SCALE. The legacy SET route is desktop-scoped and keeps DDA
// exactly as before; --capture=wgc there still falls back and says why.
CaptureDecision decideCapture(CapturePreference preference, CaptureContext context) {
  if (context == CaptureContext::LegacySet) {
    const bool fallback = preference == CapturePreference::Wgc;
    return CaptureDecision{CaptureRoute::Dda, preference,
        fallback ? kCaptureReasonLegacyFallback : kCaptureReasonLegacyDefault, fallback};
  }
  if (preference == CapturePreference::Dda)
    return CaptureDecision{CaptureRoute::Wgc, preference, kCaptureReasonScaleDdaRefused, true};
  return CaptureDecision{CaptureRoute::Wgc, preference,
      preference == CapturePreference::Auto ? kCaptureReasonAutoScale : kCaptureReasonRequested, false};
}

// Non-null only when decideCapture refused a request, so the run path reports
// each refusal once and --probe-presenter-selection can pin the exact text.
const char* captureRefusalWarning(const CaptureDecision& decision) {
  return std::string_view(decision.reason) == kCaptureReasonScaleDdaRefused
      ? kCaptureScaleDdaRefusalWarning : nullptr;
}

const char* captureRouteName(CaptureRoute route) {
  if (route == CaptureRoute::None) return "none";
  return route == CaptureRoute::Dda ? "dda" : "wgc";
}

// Pure compatibility check for the diagnostic presenter probe. A mode must not
// run and relabel a capture request it cannot honour; it is rejected as an
// invalid cell instead. Nullptr means compatible.
const char* probeCaptureRejection(bool overlayOnly, bool captureMode, CapturePreference preference) {
  if (overlayOnly && preference != CapturePreference::Auto) return "capture-unavailable-overlay-only";
  if (captureMode && preference == CapturePreference::Dda) return "capture-dda-not-supported-by-probe";
  return nullptr;
}

const char* capturePreferenceName(CapturePreference preference) {
  if (preference == CapturePreference::Wgc) return "wgc";
  if (preference == CapturePreference::Dda) return "dda";
  return "auto";
}

// Appended to every INFO PRESENTER line so a run always states both choices.
// An unhonoured request also states what was asked for and why it changed.
std::string captureReportSuffix(const CaptureDecision& decision) {
  std::string text = " capture=";
  text += captureRouteName(decision.route);
  if (decision.fallback) {
    text += " captureRequested=";
    text += capturePreferenceName(decision.requested);
    text += " captureReason=";
    text += decision.reason;
  }
  return text;
}

std::string presenterReportLine(PresenterPath path, const char* reason, HRESULT hr,
    const CaptureDecision& capture) {
  if (path == PresenterPath::Flip) return std::string(kPresenterFlipLine) + captureReportSuffix(capture);
  return std::string("INFO PRESENTER path=legacy-composition reason=") + reason + " hr=" + formatHex(hr)
      + captureReportSuffix(capture);
}

// --------------------------------------------------------------- presenter tuning
// Two diagnostic levers for the shipped legacy composition presenter on the WGC
// path. Both are inert by default and are resolved exactly like the presenter
// and capture overrides: CLI, then environment, then the default. An invalid
// value is never fatal; it warns and falls back to the default.
constexpr int kDefaultFrameLatency = 2;
constexpr bool kDefaultNewestOnly = false;

bool parseFrameLatency(std::string_view text, int& latency) {
  if (text == "1") { latency = 1; return true; }
  if (text == "2") { latency = 2; return true; }
  return false;
}

struct FrameLatencyChoice {
  int latency{kDefaultFrameLatency};
  const char* source{"default"};
  bool valid{true};
};

FrameLatencyChoice frameLatencyChoice(std::string_view cliValue, bool cliPresent,
    std::string_view envValue, bool envPresent) {
  FrameLatencyChoice choice;
  if (cliPresent) {
    choice.source = "cli";
    if (!parseFrameLatency(cliValue, choice.latency)) choice.valid = false;
    return choice;
  }
  if (envPresent) {
    choice.source = "env";
    if (!parseFrameLatency(envValue, choice.latency)) choice.valid = false;
    return choice;
  }
  return choice;
}

const char* frameLatencyWarningText(bool cli) {
  return cli ? "--frame-latency expects 1|2; using the default 2"
             : "ARC_POWER_FRAME_LATENCY expects 1|2; using the default 2";
}

bool parseNewestOnly(std::string_view text, bool& newestOnly) {
  if (text == "0") { newestOnly = false; return true; }
  if (text == "1") { newestOnly = true; return true; }
  return false;
}

struct NewestOnlyChoice {
  bool newestOnly{kDefaultNewestOnly};
  const char* source{"default"};
  bool valid{true};
};

NewestOnlyChoice newestOnlyChoice(std::string_view cliValue, bool cliPresent,
    std::string_view envValue, bool envPresent) {
  NewestOnlyChoice choice;
  if (cliPresent) {
    choice.source = "cli";
    if (!parseNewestOnly(cliValue, choice.newestOnly)) choice.valid = false;
    return choice;
  }
  if (envPresent) {
    choice.source = "env";
    if (!parseNewestOnly(envValue, choice.newestOnly)) choice.valid = false;
    return choice;
  }
  return choice;
}

const char* newestOnlyWarningText(bool cli) {
  return cli ? "--newest-only expects 0|1; using the default 0"
             : "ARC_POWER_NEWEST_ONLY expects 0|1; using the default 0";
}

// --------------------------------------------------------------- direct sample
// Diagnostic WGC AIS-only DirectRcasPs lever (off by default): bind the WGC
// capture texture directly as the RCAS SRV with a crop origin/size instead of
// copying the crop into cropTexture. CLI > environment > default; an invalid
// value warns and falls back to off, never fatal.
constexpr bool kDefaultDirectSample = false;

bool parseDirectSample(std::string_view text, bool& enabled) {
  if (text == "0") { enabled = false; return true; }
  if (text == "1") { enabled = true; return true; }
  return false;
}

struct DirectSampleChoice {
  bool enabled{kDefaultDirectSample};
  const char* source{"default"};
  bool valid{true};
};

DirectSampleChoice directSampleChoice(std::string_view cliValue, bool cliPresent,
    std::string_view envValue, bool envPresent) {
  DirectSampleChoice choice;
  if (cliPresent) {
    choice.source = "cli";
    if (!parseDirectSample(cliValue, choice.enabled)) choice.valid = false;
    return choice;
  }
  if (envPresent) {
    choice.source = "env";
    if (!parseDirectSample(envValue, choice.enabled)) choice.valid = false;
    return choice;
  }
  return choice;
}

const char* directSampleWarningText(bool cli) {
  return cli ? "--direct-sample expects 0|1; using the default 0"
             : "ARC_POWER_DIRECT_SAMPLE expects 0|1; using the default 0";
}

// Matches the bare --direct-sample (value 1) and --direct-sample=<0|1>. An
// exact empty --direct-sample= is present with an empty value and resolves to
// invalid/default off (CLI wins, never falls through to the environment).
bool matchDirectSampleArgument(std::wstring_view argument, std::string& value) {
  if (argument == L"--direct-sample") { value = "1"; return true; }
  constexpr std::wstring_view prefix = L"--direct-sample=";
  if (argument.size() < prefix.size() || argument.substr(0, prefix.size()) != prefix) return false;
  const std::wstring_view tail = argument.substr(prefix.size());
  value.assign(tail.begin(), tail.end());
  return true;
}

bool parseDirectSampleArguments(int argc, wchar_t** argv, std::string& value, bool& present) {
  present = false;
  value.clear();
  for (int index = 1; index < argc; ++index) {
    std::string matched;
    if (matchDirectSampleArgument(std::wstring_view(argv[index]), matched)) {
      value = matched;
      present = true;
    }
  }
  return present;
}

// Diagnostic queue-headroom lever for the paced WGC legacy presenter. Off by
// default: BufferCount stays 2 and the value is read back from the created
// swap chain. There is no default change without a measured A/B gate.
constexpr int kDefaultPresentBuffers = 2;

bool parsePresentBuffers(std::string_view text, int& buffers) {
  if (text == "2") { buffers = 2; return true; }
  if (text == "3") { buffers = 3; return true; }
  return false;
}

struct PresentBuffersChoice {
  int buffers{kDefaultPresentBuffers};
  const char* source{"default"};
  bool valid{true};
};

PresentBuffersChoice presentBuffersChoice(std::string_view cliValue, bool cliPresent,
    std::string_view envValue, bool envPresent) {
  PresentBuffersChoice choice;
  if (cliPresent) {
    choice.source = "cli";
    if (!parsePresentBuffers(cliValue, choice.buffers)) choice.valid = false;
    return choice;
  }
  if (envPresent) {
    choice.source = "env";
    if (!parsePresentBuffers(envValue, choice.buffers)) choice.valid = false;
    return choice;
  }
  return choice;
}

const char* presentBuffersWarningText(bool cli) {
  return cli ? "--present-buffers expects 2|3; using the default 2"
             : "ARC_POWER_PRESENT_BUFFERS expects 2|3; using the default 2";
}

// Diagnostic capture-budget lever: requested MinUpdateInterval in milliseconds
// (0 keeps the OS default). Converted to 100 ns units for put_MinUpdateInterval
// and validated against the getter readback.
constexpr unsigned kDefaultCaptureIntervalMs = 0;
constexpr unsigned kMaxCaptureIntervalMs = 1000;

bool parseCaptureIntervalMs(std::string_view text, unsigned& intervalMs) {
  if (text.empty()) return false;
  unsigned value = 0;
  for (char digit : text) {
    if (digit < '0' || digit > '9') return false;
    const unsigned part = static_cast<unsigned>(digit - '0');
    if (value > (kMaxCaptureIntervalMs - part) / 10u) return false;
    value = value * 10u + part;
  }
  intervalMs = value;
  return true;
}

struct CaptureIntervalChoice {
  unsigned ms{kDefaultCaptureIntervalMs};
  const char* source{"default"};
  bool valid{true};
};

CaptureIntervalChoice captureIntervalChoice(std::string_view cliValue, bool cliPresent,
    std::string_view envValue, bool envPresent) {
  CaptureIntervalChoice choice;
  if (cliPresent) {
    choice.source = "cli";
    if (!parseCaptureIntervalMs(cliValue, choice.ms)) choice.valid = false;
    return choice;
  }
  if (envPresent) {
    choice.source = "env";
    if (!parseCaptureIntervalMs(envValue, choice.ms)) choice.valid = false;
    return choice;
  }
  return choice;
}

const char* captureIntervalWarningText(bool cli) {
  return cli ? "--capture-interval-ms expects 0..1000; using the default 0"
             : "ARC_POWER_CAPTURE_INTERVAL_MS expects 0..1000; using the default 0";
}

// --------------------------------------------------------------- GPU priority
// Flag-gated diagnostic experiment: helper GPU scheduling priority. Off by
// default; the baseline path is unchanged. Primary lever is
// IDXGIDevice::SetGPUThreadPriority, which documents two modes in its
// Priority bit layout: bit 30 is the absolute-priority flag
// (D3DKMT_SETCONTEXTSCHEDULINGPRIORITY_ABSOLUTE in d3dkmthk.h) and bits [4:0]
// carry the priority value. Relative mode (bit 30 clear) accepts -7..7;
// absolute mode (bit 30 set, Windows 10+) accepts 0..31 where 16..29 is the
// soft-realtime band, 30 is hard realtime and 31 is internal use. Both 30 and
// 31 and the idle/normal/reserved values below 16 are not exposed. Optional
// proc:high|proc:realtime calls SetPriorityClass on the helper process.
// Tokens are comma-separated; rel and abs are mutually exclusive; unknown,
// malformed, duplicate or out-of-range tokens warn and resolve to off,
// never fatal.
constexpr int kGpuPriorityRelativeMin = -7;
constexpr int kGpuPriorityRelativeMax = 7;
constexpr int kGpuPriorityAbsoluteMin = 16;
constexpr int kGpuPriorityAbsoluteMax = 29;
constexpr int kGpuPriorityHardRealtimeMin = 30;
// Mirrors D3DKMT_SETCONTEXTSCHEDULINGPRIORITY_ABSOLUTE (d3dkmthk.h) and the
// IDXGIDevice::SetGPUThreadPriority bit 30 absolute-priority flag.
constexpr int kGpuPriorityAbsoluteFlag = 0x40000000;

enum class GpuPriorityParseError { None, Invalid, HardRealtime };

enum class GpuProcessPriority { None, High, Realtime };

struct GpuPrioritySpec {
  bool relative{};
  int relativePriority{};
  bool absolute{};
  int absolutePriority{};
  GpuProcessPriority processPriority{GpuProcessPriority::None};
  bool off() const {
    return !relative && !absolute && processPriority == GpuProcessPriority::None;
  }
};

bool parseGpuPriorityInteger(std::string_view text, int minimum, int maximum, int& value) {
  if (text.empty()) return false;
  bool negative = false;
  size_t index = 0;
  if (text[0] == '-') { negative = true; index = 1; }
  if (index >= text.size()) return false;
  if (text.size() - index > 1 && text[index] == '0') return false;
  long long magnitude = 0;
  for (; index < text.size(); ++index) {
    const char digit = text[index];
    if (digit < '0' || digit > '9') return false;
    magnitude = magnitude * 10 + (digit - '0');
    if (magnitude > 1000000) return false;
  }
  if (negative && magnitude == 0) return false;
  const long long signedValue = negative ? -magnitude : magnitude;
  if (signedValue < minimum || signedValue > maximum) return false;
  value = static_cast<int>(signedValue);
  return true;
}

INT encodeAbsoluteGpuThreadPriority(int absolutePriority) {
  return kGpuPriorityAbsoluteFlag | absolutePriority;
}

bool parseGpuPrioritySpec(std::string_view text, GpuPrioritySpec& spec, GpuPriorityParseError& error) {
  GpuPrioritySpec parsed;
  error = GpuPriorityParseError::None;
  if (text.empty() || text == "off") { spec = parsed; return true; }
  const auto reject = [&](GpuPriorityParseError reason) {
    error = reason;
    spec = GpuPrioritySpec{};
    return false;
  };
  size_t start = 0;
  while (start <= text.size()) {
    const size_t comma = text.find(',', start);
    const std::string_view token = comma == std::string_view::npos
        ? text.substr(start) : text.substr(start, comma - start);
    if (token.empty() || token == "off") return reject(GpuPriorityParseError::Invalid);
    if (token.size() > 4 && token.substr(0, 4) == "rel:") {
      if (parsed.relative || parsed.absolute) return reject(GpuPriorityParseError::Invalid);
      int value = 0;
      if (!parseGpuPriorityInteger(token.substr(4), kGpuPriorityRelativeMin, kGpuPriorityRelativeMax, value))
        return reject(GpuPriorityParseError::Invalid);
      parsed.relative = true;
      parsed.relativePriority = value;
    } else if (token.size() > 4 && token.substr(0, 4) == "abs:") {
      if (parsed.absolute || parsed.relative) return reject(GpuPriorityParseError::Invalid);
      const std::string_view number = token.substr(4);
      if (number.empty() || number[0] == '-') return reject(GpuPriorityParseError::Invalid);
      int value = 0;
      if (!parseGpuPriorityInteger(number, 0, 1000000, value)) return reject(GpuPriorityParseError::Invalid);
      if (value >= kGpuPriorityHardRealtimeMin) return reject(GpuPriorityParseError::HardRealtime);
      if (value < kGpuPriorityAbsoluteMin) return reject(GpuPriorityParseError::Invalid);
      parsed.absolute = true;
      parsed.absolutePriority = value;
    } else if (token.size() > 5 && token.substr(0, 5) == "proc:") {
      if (parsed.processPriority != GpuProcessPriority::None) return reject(GpuPriorityParseError::Invalid);
      const std::string_view name = token.substr(5);
      if (name == "high") parsed.processPriority = GpuProcessPriority::High;
      else if (name == "realtime") parsed.processPriority = GpuProcessPriority::Realtime;
      else return reject(GpuPriorityParseError::Invalid);
    } else {
      return reject(GpuPriorityParseError::Invalid);
    }
    if (comma == std::string_view::npos) break;
    start = comma + 1;
  }
  spec = parsed;
  return true;
}

std::string gpuPriorityCanonical(const GpuPrioritySpec& spec) {
  if (spec.off()) return "off";
  std::string text;
  if (spec.relative) text += "rel:" + std::to_string(spec.relativePriority);
  if (spec.absolute) {
    if (!text.empty()) text += ",";
    text += "abs:" + std::to_string(spec.absolutePriority);
  }
  if (spec.processPriority != GpuProcessPriority::None) {
    if (!text.empty()) text += ",";
    text += spec.processPriority == GpuProcessPriority::High ? "proc:high" : "proc:realtime";
  }
  return text;
}

struct GpuPriorityChoice {
  GpuPrioritySpec spec{};
  const char* source{"default"};
  bool valid{true};
  GpuPriorityParseError error{GpuPriorityParseError::None};
};

GpuPriorityChoice gpuPriorityChoice(std::string_view cliValue, bool cliPresent,
    std::string_view envValue, bool envPresent) {
  GpuPriorityChoice choice;
  if (cliPresent) {
    choice.source = "cli";
    choice.valid = parseGpuPrioritySpec(cliValue, choice.spec, choice.error);
    if (!choice.valid) choice.spec = GpuPrioritySpec{};
    return choice;
  }
  if (envPresent) {
    choice.source = "env";
    choice.valid = parseGpuPrioritySpec(envValue, choice.spec, choice.error);
    if (!choice.valid) choice.spec = GpuPrioritySpec{};
    return choice;
  }
  return choice;
}

// Diagnostic scope for the GPU priority lever: "all" (default) applies the
// resolved GPU priority once at device init, preserving prior behaviour;
// "render" boosts GPU priority only around the shared render submission and
// restores the init baseline before Present/capture. Process-class tokens are
// process-wide and stay init-once under both scopes.
enum class GpuPriorityScope { All, Render };

const char* gpuPriorityScopeName(GpuPriorityScope scope) {
  return scope == GpuPriorityScope::Render ? "render" : "all";
}

struct GpuPriorityScopeChoice {
  GpuPriorityScope scope{GpuPriorityScope::All};
  const char* source{"default"};
  bool valid{true};
};

bool parseGpuPriorityScope(std::string_view text, GpuPriorityScope& scope) {
  if (text == "all") { scope = GpuPriorityScope::All; return true; }
  if (text == "render") { scope = GpuPriorityScope::Render; return true; }
  return false;
}

GpuPriorityScopeChoice gpuPriorityScopeChoice(std::string_view cliValue, bool cliPresent,
    std::string_view envValue, bool envPresent) {
  GpuPriorityScopeChoice choice;
  if (cliPresent) {
    choice.source = "cli";
    choice.valid = parseGpuPriorityScope(cliValue, choice.scope);
    if (!choice.valid) choice.scope = GpuPriorityScope::All;
    return choice;
  }
  if (envPresent) {
    choice.source = "env";
    choice.valid = parseGpuPriorityScope(envValue, choice.scope);
    if (!choice.valid) choice.scope = GpuPriorityScope::All;
    return choice;
  }
  return choice;
}

const char* gpuPriorityScopeWarningText(bool cli) {
  return cli ? "--gpu-priority-scope expects all|render; using all"
             : "ARC_POWER_GPU_PRIORITY_SCOPE expects all|render; using all";
}

// Matches --gpu-priority-scope=<value>. Unlike probeValue() it accepts the
// empty form so --gpu-priority-scope= is treated as present/invalid (warn +
// fall back to all) rather than silently ignored.
bool matchGpuPriorityScopeArgument(std::wstring_view argument, std::string& value) {
  constexpr std::wstring_view prefix = L"--gpu-priority-scope=";
  if (argument.size() < prefix.size() || argument.substr(0, prefix.size()) != prefix) return false;
  const std::wstring_view tail = argument.substr(prefix.size());
  value.assign(tail.begin(), tail.end());
  return true;
}

bool parseGpuPriorityScopeArguments(int argc, wchar_t** argv, std::string& value, bool& present) {
  present = false;
  value.clear();
  for (int index = 1; index < argc; ++index) {
    std::string matched;
    if (matchGpuPriorityScopeArgument(std::wstring_view(argv[index]), matched)) {
      value = matched;
      present = true;
    }
  }
  return present;
}

// Matches --gpu-priority=<spec>, including the exact empty form
// --gpu-priority=, which explicitly selects off (source=cli) and must
// override a non-empty environment value. Deliberately not routed through
// probeValue(), which requires at least one value character and would ignore
// the empty form.
bool matchGpuPriorityArgument(std::wstring_view argument, std::string& value) {
  constexpr std::wstring_view prefix = L"--gpu-priority=";
  if (argument.size() < prefix.size() || argument.substr(0, prefix.size()) != prefix) return false;
  const std::wstring_view tail = argument.substr(prefix.size());
  value.assign(tail.begin(), tail.end());
  return true;
}

// Shared by wmain and --probe-gpu-priority so the real argv matching path is
// exercised headlessly.
bool parseGpuPriorityArguments(int argc, wchar_t** argv, std::string& value, bool& present) {
  present = false;
  value.clear();
  for (int index = 1; index < argc; ++index) {
    std::string matched;
    if (matchGpuPriorityArgument(std::wstring_view(argv[index]), matched)) {
      value = matched;
      present = true;
    }
  }
  return present;
}

const char* gpuPriorityWarningText(bool cli, GpuPriorityParseError error) {
  if (error == GpuPriorityParseError::HardRealtime)
    return cli ? "--gpu-priority abs:30+ rejected (30 = hard realtime, 31 = internal use); using off"
               : "ARC_POWER_GPU_PRIORITY abs:30+ rejected (30 = hard realtime, 31 = internal use); using off";
  return cli ? "--gpu-priority expects off|rel:-7..7|abs:16..29|proc:high|proc:realtime; using off"
             : "ARC_POWER_GPU_PRIORITY expects off|rel:-7..7|abs:16..29|proc:high|proc:realtime; using off";
}

std::string gpuPriorityProcessClassName(DWORD priorityClass) {
  if (priorityClass == 0) return "unavailable";
  if (priorityClass == IDLE_PRIORITY_CLASS) return "idle";
  if (priorityClass == BELOW_NORMAL_PRIORITY_CLASS) return "below-normal";
  if (priorityClass == NORMAL_PRIORITY_CLASS) return "normal";
  if (priorityClass == ABOVE_NORMAL_PRIORITY_CLASS) return "above-normal";
  if (priorityClass == HIGH_PRIORITY_CLASS) return "high";
  if (priorityClass == REALTIME_PRIORITY_CLASS) return "realtime";
  return "unknown";
}

struct GpuPriorityReport {
  std::string requested{"off"};
  std::string applied{"off"};
  HRESULT hr{S_OK};
  int gpuThreadPriority{};
  bool gpuThreadPriorityAvailable{};
  std::string processPriorityClass{"normal"};
  std::string source{"default"};
  HRESULT processHr{S_OK};
  std::string scope{"all"};
};

std::string gpuPriorityReportLine(const GpuPriorityReport& report) {
  return "INFO GPU_PRIORITY requested=" + report.requested
      + " applied=" + report.applied
      + " hr=" + formatHex(report.hr)
      + " gpuThreadPriority="
      + (report.gpuThreadPriorityAvailable ? std::to_string(report.gpuThreadPriority) : "unavailable")
      + " processPriorityClass=" + report.processPriorityClass
      + " source=" + report.source
      + " processHr=" + formatHex(report.processHr)
      + " scope=" + report.scope;
}

// Pure init plan shared by applyGpuPriority and the probe: which components
// are applied at device init and whether the GPU priority is deferred to the
// per-render boost/restore path.
struct GpuPriorityInitPlan {
  bool applyGpuAtInit{};
  bool deferGpuToRender{};
  bool applyProcessAtInit{};
  bool renderRestoreRequired{};
};

GpuPriorityInitPlan gpuPriorityInitPlan(const GpuPrioritySpec& spec, GpuPriorityScope scope) {
  GpuPriorityInitPlan plan;
  const bool needGpu = spec.relative || spec.absolute;
  plan.applyProcessAtInit = spec.processPriority != GpuProcessPriority::None;
  if (scope == GpuPriorityScope::Render && needGpu) {
    plan.deferGpuToRender = true;
    plan.renderRestoreRequired = true;
  } else {
    plan.applyGpuAtInit = needGpu;
  }
  return plan;
}

INT encodedGpuThreadPriority(const GpuPrioritySpec& spec) {
  return spec.absolute ? encodeAbsoluteGpuThreadPriority(spec.absolutePriority) : spec.relativePriority;
}

enum class GpuPriorityWaitOutcome { Ready, Timeout, Failed };

struct GpuRenderPriorityAfterWait {
  bool restoreRequired{};
  bool presentAllowed{true};
  bool countTimeout{};
};

// Pure fallback decision: if a boost was applied, always restore (success or
// timeout/failure) and allow Present/next capture to proceed at baseline; a
// non-ready wait is counted as a render-scope timeout diagnostic.
GpuRenderPriorityAfterWait gpuRenderPriorityAfterWait(bool boosted, GpuPriorityWaitOutcome outcome) {
  GpuRenderPriorityAfterWait result;
  result.restoreRequired = boosted;
  result.presentAllowed = true;
  result.countTimeout = boosted && outcome != GpuPriorityWaitOutcome::Ready;
  return result;
}

// Pure ordering model used by --probe-gpu-priority: boost precedes render;
// render precedes EndQuery+Flush and the bounded wait; restore follows the
// wait (or render on an exception path) and precedes Present.
enum class GpuRenderPriorityStep { Boost, Render, EndQuery, Flush, WaitReady, WaitTimeout, WaitFailed, Restore, Present };

bool gpuRenderPriorityStepsValid(const std::vector<GpuRenderPriorityStep>& steps) {
  const auto indexOf = [&](GpuRenderPriorityStep step) -> int {
    int found = -1;
    for (size_t index = 0; index < steps.size(); ++index) {
      if (steps[index] != step) continue;
      if (found >= 0) return -2;
      found = static_cast<int>(index);
    }
    return found;
  };
  const int boost = indexOf(GpuRenderPriorityStep::Boost);
  const int restore = indexOf(GpuRenderPriorityStep::Restore);
  const int render = indexOf(GpuRenderPriorityStep::Render);
  const int endQuery = indexOf(GpuRenderPriorityStep::EndQuery);
  const int flush = indexOf(GpuRenderPriorityStep::Flush);
  const int present = indexOf(GpuRenderPriorityStep::Present);
  const int ready = indexOf(GpuRenderPriorityStep::WaitReady);
  const int timeout = indexOf(GpuRenderPriorityStep::WaitTimeout);
  const int failed = indexOf(GpuRenderPriorityStep::WaitFailed);
  if (boost == -2 || restore == -2 || render == -2 || endQuery == -2 || flush == -2 || present == -2) return false;
  const int waitCount = (ready >= 0 ? 1 : 0) + (timeout >= 0 ? 1 : 0) + (failed >= 0 ? 1 : 0);
  if (waitCount > 1) return false;
  const bool hasWait = waitCount == 1;
  const int wait = ready >= 0 ? ready : (timeout >= 0 ? timeout : failed);
  if (present >= 0 && present != static_cast<int>(steps.size()) - 1) return false;
  if (boost >= 0) {
    if (restore < 0 || render < 0 || boost > render) return false;
    if (present >= 0 && present < restore) return false;
    for (size_t index = static_cast<size_t>(restore) + 1; index < steps.size(); ++index) {
      if (steps[index] != GpuRenderPriorityStep::Present) return false;
    }
    if (hasWait) {
      if (endQuery < 0 || flush < 0) return false;
      if (!(render < endQuery && endQuery < flush && flush < wait && wait < restore)) return false;
    } else {
      if (endQuery >= 0 || flush >= 0) return false;
      if (restore < render) return false;
    }
  } else {
    if (restore >= 0 || hasWait || endQuery >= 0 || flush >= 0) return false;
  }
  return true;
}

// Deferred render-scope state handed from applyGpuPriority at device init to
// Runtime: the DXGI device (for per-render SetGPUThreadPriority) and the
// baseline priority readback to restore.
struct GpuRenderPriorityState {
  ComPtr<IDXGIDevice> dxgiDevice;
  bool baselineAvailable{};
  INT baselinePriority{};
};

// --------------------------------------------------------------- present cadence
// Third diagnostic lever for the same legacy WGC presenter. "source" is today's
// behaviour: one present per captured frame, paced by the frame-latency
// waitable. "display" decouples the two: the shader still runs only when a new
// capture arrives, but a display tick re-presents the already-sharpened texture
// even when no new frame exists, so the visible series follows the compositor
// instead of the capture source. "tick" is the flag-gated compositor-clock
// experiment: it is paced by DCompositionWaitForCompositorClock (Windows 11,
// build 22000+), presents only a new GPU-submitted frame (never re-presents the
// same sharpened frame), and enforces --present-min-ticks. It never changes the
// default "source" path.
enum class PresentCadence { Source, Display, Tick };

constexpr PresentCadence kDefaultPresentCadence = PresentCadence::Source;

bool parsePresentCadence(std::string_view text, PresentCadence& cadence) {
  if (text == "source") { cadence = PresentCadence::Source; return true; }
  if (text == "display") { cadence = PresentCadence::Display; return true; }
  if (text == "tick") { cadence = PresentCadence::Tick; return true; }
  return false;
}

const char* presentCadenceName(PresentCadence cadence) {
  if (cadence == PresentCadence::Display) return "display";
  if (cadence == PresentCadence::Tick) return "tick";
  return "source";
}

struct PresentCadenceChoice {
  PresentCadence cadence{kDefaultPresentCadence};
  const char* source{"default"};
  bool valid{true};
};

PresentCadenceChoice presentCadenceChoice(std::string_view cliValue, bool cliPresent,
    std::string_view envValue, bool envPresent) {
  PresentCadenceChoice choice;
  if (cliPresent) {
    choice.source = "cli";
    if (!parsePresentCadence(cliValue, choice.cadence)) choice.valid = false;
    return choice;
  }
  if (envPresent) {
    choice.source = "env";
    if (!parsePresentCadence(envValue, choice.cadence)) choice.valid = false;
    return choice;
  }
  return choice;
}

const char* presentCadenceWarningText(bool cli) {
  return cli ? "--present-cadence expects source|display|tick; using the default source"
             : "ARC_POWER_PRESENT_CADENCE expects source|display|tick; using the default source";
}

// Minimum compositor-tick quantum for --present-cadence=tick. Default 2 (one
// present per two compositor ticks); 1 allows a present on every tick. Only
// consumed by tick mode; source/display are untouched.
constexpr int kDefaultPresentMinTicks = 2;
// Wall-clock tolerance subtracted from minTicks * compositor period when the
// live tick loop grants an eligible tick edge from phase timing. Kept below the
// pre-registered 1.0 ms sub-2T guard so a present is never scheduled earlier
// than minTicks*T - 1.0 ms, while still tolerating wait-return jitter.
constexpr double kTickSpacingSlackMs = 0.75;

bool parsePresentMinTicks(std::string_view text, int& minTicks) {
  if (text == "1") { minTicks = 1; return true; }
  if (text == "2") { minTicks = 2; return true; }
  return false;
}

struct PresentMinTicksChoice {
  int minTicks{kDefaultPresentMinTicks};
  const char* source{"default"};
  bool valid{true};
};

PresentMinTicksChoice presentMinTicksChoice(std::string_view cliValue, bool cliPresent,
    std::string_view envValue, bool envPresent) {
  PresentMinTicksChoice choice;
  if (cliPresent) {
    choice.source = "cli";
    if (!parsePresentMinTicks(cliValue, choice.minTicks)) choice.valid = false;
    return choice;
  }
  if (envPresent) {
    choice.source = "env";
    if (!parsePresentMinTicks(envValue, choice.minTicks)) choice.valid = false;
    return choice;
  }
  return choice;
}

const char* presentMinTicksWarningText(bool cli) {
  return cli ? "--present-min-ticks expects 1|2; using the default 2"
             : "ARC_POWER_PRESENT_MIN_TICKS expects 1|2; using the default 2";
}

// ------------------------------------------------ compositor clock (tick mode)
// DCompositionWaitForCompositorClock is a Windows 11 (build 22000+) API and is
// loaded dynamically from dcomp.dll so the helper never hard-imports a symbol
// that is missing on Windows 10. Missing API or an older build falls back to
// the unchanged source cadence with a report line.
using WaitForCompositorClockFn = DWORD (WINAPI *)(UINT, const HANDLE*, DWORD);
constexpr unsigned kTickClockMinimumBuild = 22000;
// STATUS_GRAPHICS_PRESENT_OCCLUDED returned by the wait when the display is off.
constexpr DWORD kStatusGraphicsPresentOccluded = 0xC01E0006u;

struct CompositorClockSupport {
  bool supported{false};
  const char* reason{"dcomp-api-missing"};
};

CompositorClockSupport tickClockSupport(unsigned buildNumber, bool apiAvailable) {
  if (!apiAvailable) return {false, "dcomp-api-missing"};
  if (buildNumber < kTickClockMinimumBuild) return {false, "windows-build"};
  return {true, "ok"};
}

struct CompositorClock {
  WaitForCompositorClockFn wait{};
  unsigned buildNumber{};
  bool supported{};
  const char* reason{"dcomp-api-missing"};
};

CompositorClock g_compositorClock{};

// Pure tick planner shared by the product loop and --probe-tick-plan. Returns
// Present, Skip or Hold without touching a device or a compositor clock.
enum class TickPlanAction { Hold, Skip, Present };

struct TickPlanInputs {
  bool newFrame{};              // a new, not-yet-presented frame is pending
  // Completion definition (amended 2026-12-30, GPU-submitted ordering): a
  // render+flush submitted on the same immediate context is presentable at the
  // next eligible tick without waiting for the GPU event query. DXGI flip/DComp
  // queue ordering guarantees submitted GPU work completes before display; the
  // waitable frame-latency token still gates backbuffer reuse. A render that was
  // not submitted (incomplete submission) is never presentable.
  bool renderSubmitted{};       // render + flush was submitted to the GPU
  bool renderQueryComplete{};   // diagnostic only: GPU completion query is done
  bool frameAlreadyPresented{}; // duplicate guard: same frame already shown
  unsigned long long tick{};    // current compositor tick index
  bool hasLastPresent{};        // false until the first accepted present
  unsigned long long lastPresentTick{};
  unsigned minTicks{kDefaultPresentMinTicks}; // --present-min-ticks (1|2)
  // Tick-spacing eligibility. When the live loop knows the compositor period it
  // passes wall-clock spacing since the last present tick edge, so a tick edge
  // that was not observed (the loop was busy rendering or presenting across it)
  // does not shift the min-ticks grid and stretch the next present to 3T. The
  // pure counter path stays the default for the planner and the device-free
  // model.
  bool tickSpacingKnown{};      // caller supplies wall-clock tick spacing
  bool tickSpacingOk{true};     // elapsed >= minTicks * period - slack
  bool occluded{};              // compositor clock reported display occluded
  bool clockAvailable{true};    // false on Win10 / missing / failed clock API
  bool stop{};                  // stop/teardown requested
};

struct TickPlanDecision {
  TickPlanAction action{TickPlanAction::Hold};
  const char* reason{"hold"};
};

TickPlanDecision planTickPresent(const TickPlanInputs& inputs) {
  if (inputs.stop) return {TickPlanAction::Skip, "stop"};
  if (!inputs.clockAvailable) return {TickPlanAction::Hold, "clock-unavailable"};
  if (inputs.occluded) return {TickPlanAction::Skip, "occluded"};
  if (!inputs.newFrame) return {TickPlanAction::Hold, "no-new-frame"};
  if (inputs.frameAlreadyPresented) return {TickPlanAction::Hold, "duplicate"};
  // GPU-submitted ordering: the submitted render is presentable even while the
  // diagnostic completion query is still pending. An unsubmitted/incomplete
  // render still holds.
  if (!inputs.renderSubmitted) return {TickPlanAction::Hold, "render-incomplete"};
  if (inputs.hasLastPresent && inputs.tick <= inputs.lastPresentTick)
    return {TickPlanAction::Hold, "same-tick"};
  const bool minTicksCounterOk = !inputs.hasLastPresent
      || inputs.tick >= inputs.lastPresentTick + static_cast<unsigned long long>(inputs.minTicks);
  const bool minTicksOk = inputs.tickSpacingKnown ? inputs.tickSpacingOk : minTicksCounterOk;
  if (!minTicksOk) return {TickPlanAction::Hold, "min-ticks"};
  return {TickPlanAction::Present, "present"};
}

// Tick-loop ordering contract shared by the product loop, the probe loops and
// --probe-tick-plan. A rendered frame (submitted+flushed, query pending or
// complete) owns the back buffer and its admission token until it is presented
// or discarded;
// readiness never depends on a newer staged capture. Render-ahead may only run
// when no ready frame is held, a staged capture exists and the display is not
// occluded, so waiting for the next tick can drain newest captures into the
// staged slot without ever overwriting a ready frame.
bool tickReadyFrameHeld(bool presentationPending, bool frameAdmitted, bool hasRenderedFrame) {
  return presentationPending && frameAdmitted && hasRenderedFrame;
}

bool tickMayRenderAhead(bool readyFrameHeld, bool stagedFrame, bool occluded) {
  return !readyFrameHeld && stagedFrame && !occluded;
}

// What one loop iteration may do once a presentation slot and a capture drain
// are both resolved. Kept pure so the device-free probe can drive a synthetic
// tick sequence through the same decision the product loop takes: a display
// cadence tick re-presents the existing image instead of re-running the shader.
enum class CadenceAction { Wait, Render, PresentDuplicate };

CadenceAction cadenceAction(PresentCadence cadence, bool captureAvailable, bool hasRenderedContent) {
  if (captureAvailable) return CadenceAction::Render;
  if (cadence == PresentCadence::Display && hasRenderedContent) return CadenceAction::PresentDuplicate;
  return CadenceAction::Wait;
}

// Pending-Present pacing. A rejected Present (WAS_STILL_DRAWING) leaves the
// admitted, rendered image pending while capture keeps draining. The newest
// capture replaces it (token-preserving); retries are bounded to a sub-frame
// cadence (re-baselined from 8 ms after the live regression) and an image is
// abandoned only after kPendingStaleMs.
constexpr double kPendingRetryMs = 2.0;
constexpr double kPendingStaleMs = 100.0;
constexpr int kWindowIdentityCheckMs = 100;
constexpr int kCaptureSummaryMs = 5000;

enum class PendingDecision { Wait, ReplaceAndPresent, RetryPresent, DiscardStale };
struct PendingInputs {
  bool pending{};
  bool captureAvailable{};
  bool captureIsNewer{};
  double pendingAgeMs{};
  double sinceAttemptMs{};
};

PendingDecision pendingDecision(const PendingInputs& inputs) {
  if (inputs.captureAvailable && inputs.pending && inputs.captureIsNewer) return PendingDecision::ReplaceAndPresent;
  if (inputs.pending && inputs.pendingAgeMs >= kPendingStaleMs) return PendingDecision::DiscardStale;
  if (inputs.pending && inputs.sinceAttemptMs >= kPendingRetryMs) return PendingDecision::RetryPresent;
  return PendingDecision::Wait;
}

// When the WGC loop may check out and stage a captured frame relative to the
// presentation token. A pending image already holds its token (preserved across
// replacements). Otherwise admit before draining when an overlay exists, or
// after the first overlay creation; never stage first and wait afterwards.
enum class WgcAdmitPhase { Held, BeforeDrain, AfterOverlayCreate };

WgcAdmitPhase wgcAdmitPhase(bool presentationPending, bool overlayExists, bool frameAdmitted) {
  if (frameAdmitted || presentationPending) return WgcAdmitPhase::Held;
  return overlayExists ? WgcAdmitPhase::BeforeDrain : WgcAdmitPhase::AfterOverlayCreate;
}

// Appended to the legacy presenter line on the paced WGC path. "latency" is the
// value read back with GetMaximumFrameLatency, not the request; waitable states
// whether the swap chain was created with the waitable flag (required for the
// latency to pace admission).
std::string presenterTuningSuffix(int latency, bool waitable, bool newestOnly,
    PresentCadence cadence, int buffers = kDefaultPresentBuffers,
    int minTicks = kDefaultPresentMinTicks, const char* clockName = "compositor",
    const char* fallback = nullptr, bool directSample = false) {
  std::string line = std::string(" latency=") + std::to_string(latency)
      + " waitable=" + (waitable ? "true" : "false")
      + " newestOnly=" + (newestOnly ? "1" : "0")
      + " cadence=" + presentCadenceName(cadence)
      + " buffers=" + std::to_string(buffers);
  // Tick mode carries its own resolved quantum and clock state; source and
  // display keep the exact previous line.
  if (cadence == PresentCadence::Tick) {
    line += " minTicks=" + std::to_string(minTicks) + " clock=" + clockName;
    if (fallback) line += std::string(" fallback=") + fallback;
  }
  // Flag-off output stays byte-identical; the diagnostic is reported only
  // when explicitly enabled.
  if (directSample) line += " directSample=1";
  return line;
}

// Hit testing for the flip presenter lives in WM_NCHITTEST; SetWindowRgn stays
// on the legacy path only because it forces composition.
struct OverlayHitState {
  RECT region{};
  bool flipPresenter{};
  bool interactive{};
};
OverlayHitState g_overlayHit;

// Resolved once in wmain from --presenter / ARC_POWER_PRESENTER / the default.
PresenterPreference g_presenterPreference{PresenterPreference::Auto};
// Resolved once in wmain from --capture / ARC_POWER_CAPTURE / the default.
CapturePreference g_capturePreference{CapturePreference::Auto};
// Resolved once in wmain from --frame-latency / ARC_POWER_FRAME_LATENCY.
// Applies to the legacy composition presenter on the WGC path only.
int g_frameLatency{2};
// Resolved once in wmain from --newest-only / ARC_POWER_NEWEST_ONLY. When set,
// the WGC path drains every queued capture and renders only the newest one.
bool g_newestOnly{false};
// Resolved once in wmain from --direct-sample / ARC_POWER_DIRECT_SAMPLE.
// Diagnostic off-by-default WGC AIS-only DirectRcasPs lever: read the capture
// texture directly (crop origin/size in the shader) instead of copying it to
// cropTexture first.
bool g_directSample{false};
// Resolved once in wmain from --present-cadence / ARC_POWER_PRESENT_CADENCE.
// Applies to the legacy composition presenter on the WGC path only.
PresentCadence g_presentCadence{kDefaultPresentCadence};
// Resolved once in wmain from --present-min-ticks / ARC_POWER_PRESENT_MIN_TICKS.
// Only consumed by --present-cadence=tick; default 2.
int g_presentMinTicks{kDefaultPresentMinTicks};
// Resolved once in wmain from --present-buffers / ARC_POWER_PRESENT_BUFFERS.
// Diagnostic-only; default 2 is unchanged.
int g_presentBuffers{kDefaultPresentBuffers};
// Resolved once in wmain from --capture-interval-ms / ARC_POWER_CAPTURE_INTERVAL_MS.
unsigned g_captureIntervalMs{kDefaultCaptureIntervalMs};
// Resolved once in wmain from --gpu-priority / ARC_POWER_GPU_PRIORITY.
// Diagnostic-only; default off leaves the helper unchanged.
GpuPriorityChoice g_gpuPriorityChoice{};
// Resolved once in wmain from --gpu-priority-scope /
// ARC_POWER_GPU_PRIORITY_SCOPE. Default all preserves the init-once behaviour.
GpuPriorityScope g_gpuPriorityScope{GpuPriorityScope::All};
// Bounded wait for the render-scope completion query before restoring GPU
// priority; a timeout/failure restores and continues, never blocks Present.
constexpr DWORD kGpuPriorityRenderWaitMs = 50;

// Applies the resolved GPU/process priority once per device creation (including
// recreated devices), then logs readbacks. Failure is never fatal and warns
// once per failure category; the helper continues with baseline priority.
// Scope=render defers a rel/abs GPU token to the per-render boost/restore path
// and hands the DXGI device + baseline readback to the runtime via renderState;
// process-class tokens are process-wide and still applied once here.
void applyGpuPriority(ID3D11Device* device, GpuRenderPriorityState* renderState = nullptr) {
  const GpuPriorityChoice& choice = g_gpuPriorityChoice;
  const GpuPriorityScope scope = g_gpuPriorityScope;
  const GpuPriorityInitPlan plan = gpuPriorityInitPlan(choice.spec, scope);
  GpuPriorityReport report;
  report.requested = gpuPriorityCanonical(choice.spec);
  report.source = choice.source;
  report.applied = choice.spec.off() ? "off" : "none";
  report.hr = S_OK;
  report.processHr = S_OK;
  report.scope = gpuPriorityScopeName(scope);

  ComPtr<IDXGIDevice> dxgiDevice;
  if (device && SUCCEEDED(device->QueryInterface(IID_PPV_ARGS(dxgiDevice.GetAddressOf())))) {
    // Queried even when off so the readback proves the baseline.
  }

  static std::atomic<bool> deviceQueryWarningLogged{false};
  static std::atomic<bool> gpuWarningLogged{false};
  static std::atomic<bool> processWarningLogged{false};
  static std::atomic<bool> renderScopeDeviceWarningLogged{false};
  const auto warnOnce = [](std::atomic<bool>& flag, const std::string& text) {
    if (!flag.exchange(true)) warning(text);
  };

  bool gpuApplied = false;
  if (plan.applyGpuAtInit && !dxgiDevice) {
    report.hr = E_NOINTERFACE;
    warnOnce(deviceQueryWarningLogged,
        "GPU_PRIORITY deviceQuery=IDXGIDevice hr=" + formatHex(report.hr) + "; GPU priority unchanged");
  } else if (plan.applyGpuAtInit) {
    const INT priority = encodedGpuThreadPriority(choice.spec);
    report.hr = dxgiDevice->SetGPUThreadPriority(priority);
    if (SUCCEEDED(report.hr)) {
      gpuApplied = true;
    } else {
      warnOnce(gpuWarningLogged,
          "GPU_PRIORITY SetGPUThreadPriority(" + std::to_string(priority) + ") hr="
          + formatHex(report.hr) + " priority unchanged");
    }
  } else if (plan.deferGpuToRender && !dxgiDevice) {
    // Scope=render: the GPU component is deferred, but without an IDXGIDevice
    // the per-render boost can never run. Warn once; process tokens still apply.
    report.hr = E_NOINTERFACE;
    warnOnce(renderScopeDeviceWarningLogged,
        "GPU_PRIORITY deviceQuery=IDXGIDevice hr=" + formatHex(report.hr)
        + "; render-scope GPU boost unavailable");
  }

  bool processApplied = false;
  if (plan.applyProcessAtInit) {
    const bool high = choice.spec.processPriority == GpuProcessPriority::High;
    const DWORD targetClass = high ? HIGH_PRIORITY_CLASS : REALTIME_PRIORITY_CLASS;
    if (SetPriorityClass(GetCurrentProcess(), targetClass)) {
      processApplied = true;
    } else {
      const DWORD code = GetLastError();
      report.processHr = code ? HRESULT_FROM_WIN32(code) : E_FAIL;
      warnOnce(processWarningLogged,
          "GPU_PRIORITY SetPriorityClass(" + std::string(high ? "HIGH" : "REALTIME") + ") failed hr="
          + formatHex(report.processHr) + " process priority unchanged");
    }
  }

  GpuPrioritySpec appliedSpec;
  if (gpuApplied) {
    if (choice.spec.relative) {
      appliedSpec.relative = true;
      appliedSpec.relativePriority = choice.spec.relativePriority;
    } else {
      appliedSpec.absolute = true;
      appliedSpec.absolutePriority = choice.spec.absolutePriority;
    }
  }
  if (processApplied) appliedSpec.processPriority = choice.spec.processPriority;
  if (!choice.spec.off()) report.applied = appliedSpec.off() ? "none" : gpuPriorityCanonical(appliedSpec);

  INT priorityReadback = 0;
  bool priorityReadbackAvailable = false;
  if (dxgiDevice) {
    if (SUCCEEDED(dxgiDevice->GetGPUThreadPriority(&priorityReadback))) {
      report.gpuThreadPriority = priorityReadback;
      report.gpuThreadPriorityAvailable = true;
      priorityReadbackAvailable = true;
    }
  }
  if (renderState) {
    renderState->dxgiDevice.Reset();
    renderState->baselineAvailable = false;
    renderState->baselinePriority = 0;
    if (plan.deferGpuToRender && dxgiDevice) {
      renderState->dxgiDevice = dxgiDevice;
      renderState->baselineAvailable = priorityReadbackAvailable;
      renderState->baselinePriority = priorityReadbackAvailable ? priorityReadback : 0;
    }
  }
  report.processPriorityClass = gpuPriorityProcessClassName(GetPriorityClass(GetCurrentProcess()));
  statusLine(gpuPriorityReportLine(report));
}

bool isInsideFlipHitRegion(LONG x, LONG y) {
  return g_overlayHit.flipPresenter && g_overlayHit.interactive
      && x >= g_overlayHit.region.left && x < g_overlayHit.region.right
      && y >= g_overlayHit.region.top && y < g_overlayHit.region.bottom;
}

// Counters shared by the product path and the pacing probe. "abandoned" counts
// rendered/admitted frames that were permanently discarded without a successful
// Present. "admissionDepthMax" is the helper's own software admission depth
// (frames admitted but not yet released); it is NOT the DXGI/DWM queue depth.
struct PresentPacing {
  unsigned long long presented{}, abandoned{}, stillDrawing{}, failures{}, occluded{};
  // Captured frames that a newer frame replaced before the shader pass. This is
  // never an "abandoned" frame: it was never admitted, rendered or presented.
  // Counted for --newest-only=1 and for every --present-cadence=display run,
  // which never queues more than one pending render.
  unsigned long long superseded{};
  // Presents that re-displayed the already-rendered texture because no new
  // capture existed. Never a shader pass, never a superseded capture, and never
  // an abandoned frame: the image was admitted, rendered and accepted.
  unsigned long long duplicatePresents{};
  // Pending images replaced by a newer capture while Present was busy. The
  // admission/waitable token is preserved, so these are not abandoned.
  unsigned long long pendingReplaced{};
  // Pending images discarded after kPendingStaleMs; each also increments
  // abandoned exactly once.
  unsigned long long staleTimeouts{};
  unsigned pendingDepth{}, admissionDepthMax{};
};

// Records one software admission. Tests and the product path both use this so
// the maximum is derived, never seeded.
void noteAdmission(PresentPacing& pacing) {
  ++pacing.pendingDepth;
  if (pacing.pendingDepth > pacing.admissionDepthMax) pacing.admissionDepthMax = pacing.pendingDepth;
}

enum class PresentApply { Presented, Deferred, DeviceLost };

PresentApply applyPresentResult(HRESULT hr, PresentPacing& pacing) {
  const auto releaseAdmission = [&pacing] { if (pacing.pendingDepth) --pacing.pendingDepth; };
  if (hr == DXGI_ERROR_DEVICE_REMOVED || hr == DXGI_ERROR_DEVICE_RESET) {
    ++pacing.failures; ++pacing.abandoned; releaseAdmission();
    return PresentApply::DeviceLost;
  }
  if (hr == DXGI_ERROR_WAS_STILL_DRAWING) {
    // The flip path presents with Present(0, 0); a full queue blocks instead of
    // rejecting. Were the driver to reject anyway, the frame stays admitted so
    // the next iteration re-presents it - never abandoned.
    ++pacing.stillDrawing;
    return PresentApply::Deferred;
  }
  if (hr == DXGI_STATUS_OCCLUDED) {
    // Success code, but nothing reached the display: reported separately and
    // never counted as a present.
    ++pacing.occluded; releaseAdmission();
    return PresentApply::Presented;
  }
  if (FAILED(hr)) {
    // A generic Present failure consumed the frame without displaying it. That
    // is a discard and must be counted, not hidden behind a redraw.
    ++pacing.failures; ++pacing.abandoned; releaseAdmission();
    return PresentApply::Deferred;
  }
  ++pacing.presented; releaseAdmission();
  return PresentApply::Presented;
}

LRESULT CALLBACK overlayProc(HWND hwnd, UINT message, WPARAM wparam, LPARAM lparam) {
  if (g_cursorTransform.handleRedraw(message)) return 0;
  if (message == WM_MOUSEACTIVATE) return MA_NOACTIVATE;
  if (message == WM_NCHITTEST && g_overlayHit.flipPresenter) {
    // The flip presenter cannot carry a window region without composition, so
    // pass-through is decided here: AIS stays click-through, ASR accepts input
    // only inside the scaled hit region.
    POINT point{GET_X_LPARAM(lparam), GET_Y_LPARAM(lparam)};
    if (!ScreenToClient(hwnd, &point)) return HTTRANSPARENT;
    return isInsideFlipHitRegion(point.x, point.y) ? HTCLIENT : HTTRANSPARENT;
  }
  if (message == WM_SETCURSOR) {
    // Combined ASR+AIS owns the displayed frame: HTCLIENT re-asserts the
    // blank/fallback and never calls SetCursor(nullptr); non-HTCLIENT releases
    // our blank/snapshot and defers to DefWindowProcW. The AIS-only route
    // (prepared false) keeps its click-through arrow path unchanged.
    LRESULT combinedResult{};
    if (g_combinedAsrCursor.handleSetCursor(hwnd, message, wparam, lparam, combinedResult))
      return combinedResult;
    if (LOWORD(lparam) == HTCLIENT) {
      // The overlay does not own the game's cursor. Explicitly reset it to the
      // normal pointer so a wait cursor set by the background game cannot stick
      // over the scaled output while the overlay is the hit-test window.
      SetCursor(g_cursorTransform.active() ? nullptr : LoadCursorW(nullptr, MAKEINTRESOURCEW(32512)));
      return TRUE;
    }
  }
  if (message == WM_CAPTURECHANGED && reinterpret_cast<HWND>(lparam) != hwnd) {
    if (g_mouse.game) combinedOverlayCaptureLost(hwnd);
    else if (g_mouse.buttons) clearMouseForwarding(hwnd);
    return 0;
  }
  auto emitCombined = [](const MouseEvent& event) { enqueueCombinedOverlayEvent(event); };
  if (message == WM_MOUSEMOVE) {
    MouseEvent event{};
    if (mapOverlayMouseEvent(hwnd, message, wparam, lparam, false, event))
      g_combinedOverlayMouse.recordAndDeliver(event, false, hwnd, emitCombined);
    return 0;
  }
  if (message == WM_LBUTTONDOWN || message == WM_RBUTTONDOWN || message == WM_MBUTTONDOWN || message == WM_XBUTTONDOWN) {
    if (g_mouse.game && g_combinedOverlayMouse.held())
      g_combinedOverlayMouse.preReconcileForButton(message, wparam, hwnd, emitCombined);
    MouseEvent event{};
    if (mapOverlayMouseEvent(hwnd, message, wparam, lparam, false, event))
      g_combinedOverlayMouse.recordAndDeliver(event, false, hwnd, emitCombined);
    return message == WM_XBUTTONDOWN ? TRUE : 0;
  }
  if (message == WM_LBUTTONUP || message == WM_RBUTTONUP || message == WM_MBUTTONUP || message == WM_XBUTTONUP) {
    const auto* edge = buttonEdge(message, wparam);
    if (g_mouse.game && g_combinedOverlayMouse.held())
      g_combinedOverlayMouse.preReconcileForButton(message, wparam, hwnd, emitCombined);
    MouseEvent event{};
    if (mapOverlayMouseEvent(hwnd, message, wparam, lparam, true, event)) {
      g_combinedOverlayMouse.recordAndDeliver(event, false, hwnd, emitCombined);
    } else if (g_mouse.game && edge) {
      // The release point could not be mapped; still deliver the latched
      // (press or last drag) up to the held gesture's original recipient.
      g_combinedOverlayMouse.emitHeldButtonUp(edge->bit, hwnd, emitCombined);
    }
    return message == WM_XBUTTONUP ? TRUE : 0;
  }
  if (message == WM_MOUSEWHEEL || message == WM_MOUSEHWHEEL) {
    forwardMouse(hwnd, message, wparam, lparam); return 0;
  }
  return DefWindowProcW(hwnd, message, wparam, lparam);
}

bool parseUnsignedDecimal(std::string_view text, unsigned long long maximum, unsigned long long& value) {
  if (text.empty()) return false;
  value = 0;
  for (char digit : text) {
    if (digit < '0' || digit > '9') return false;
    const unsigned part = static_cast<unsigned>(digit - '0');
    if (part > maximum) return false;
    if (value > (maximum - part) / 10) return false;
    value = value * 10 + part;
  }
  return true;
}

bool parseAsrCommand(const std::string& line, DWORD& pid, unsigned long long& creation) {
  std::istringstream input(line);
  std::string verb, pidText, creationText, extra;
  unsigned long long parsedPid{};
  if (!(input >> verb >> pidText) || verb != "ASR" || !parseUnsignedDecimal(pidText, MAXDWORD, parsedPid)) return false;
  pid = static_cast<DWORD>(parsedPid);
  creation = 0;
  if (pid == 0) return !(input >> extra);
  if (!(input >> creationText) || !parseUnsignedDecimal(creationText, ULLONG_MAX, creation) || creation == 0) return false;
  return !(input >> extra);
}

bool parseStopCommand(const std::string& line) {
  std::istringstream input(line);
  std::string verb, extra;
  return (input >> verb) && verb == "STOP" && !(input >> extra);
}

bool parseScaleCommand(const std::string& line, DWORD& pid, unsigned long long& creation, bool& upscale, int& percent) {
  std::istringstream input(line);
  std::string verb, pidText, creationText, upscaleText, percentText, extra;
  unsigned long long parsedPid{}, parsedCreation{}, parsedUpscale{}, parsedPercent{};
  if (!(input >> verb >> pidText >> creationText >> upscaleText >> percentText) || verb != "SCALE"
      || (input >> extra) || !parseUnsignedDecimal(pidText, MAXDWORD, parsedPid)
      || !parseUnsignedDecimal(creationText, ULLONG_MAX, parsedCreation)
      || !parseUnsignedDecimal(upscaleText, 1, parsedUpscale)
      || !parseUnsignedDecimal(percentText, 100, parsedPercent)) return false;
  if (parsedPid == 0) {
    if (parsedCreation || parsedUpscale || parsedPercent) return false;
  } else if (parsedCreation == 0 || (parsedUpscale == 0 && parsedPercent == 0)) return false;
  pid = static_cast<DWORD>(parsedPid);
  creation = parsedCreation;
  upscale = parsedUpscale != 0;
  percent = static_cast<int>(parsedPercent);
  return true;
}

bool nativeCommandParserProbe() {
  const auto accepts = [](const char* line, bool expected) {
    DWORD pid{}; unsigned long long creation{};
    const bool actual = parseAsrCommand(line, pid, creation);
    if (actual != expected) error(std::string("ASR parser probe mismatch for: ") + line);
    return actual == expected;
  };
  const auto acceptsScale = [](const char* line, bool expected) {
    DWORD pid{}; unsigned long long creation{}; bool upscale{}; int percent{};
    const bool actual = parseScaleCommand(line, pid, creation, upscale, percent);
    if (actual != expected) error(std::string("Scale parser probe mismatch for: ") + line);
    return actual == expected;
  };
  bool valid = accepts("ASR 0", true) && accepts("ASR 0 1", false) &&
      accepts("ASR 123 456", true) && accepts("ASR 123", false) &&
      accepts("ASR 123 ", false) && accepts("", false) &&
      accepts("ASR 123 -1", false) && accepts("ASR 123 18446744073709551616", false) &&
      accepts("ASR 123 0", false) && parseStopCommand("STOP") && !parseStopCommand("STOP extra") &&
      acceptsScale("SCALE 0 0 0 0", true) && acceptsScale("SCALE 123 456 1 50", true) &&
      acceptsScale("SCALE 123 456 0 50", true) && acceptsScale("SCALE 123 456 0 0", false) &&
      acceptsScale("SCALE 0 0 1 50", false) && acceptsScale("SCALE 123 0 1 50", false) &&
      acceptsScale("SCALE 123 456 2 50", false) && acceptsScale("SCALE 123 456 1 101", false);

  // New diagnostic CLI flags: --present-buffers=<2|3> and
  // --capture-interval-ms=<0..1000>, aftermath precedence and pinned warnings.
  int buffers = 0;
  valid = valid && parsePresentBuffers("2", buffers) && buffers == 2
      && parsePresentBuffers("3", buffers) && buffers == 3
      && !parsePresentBuffers("1", buffers) && !parsePresentBuffers("4", buffers)
      && !parsePresentBuffers("", buffers) && !parsePresentBuffers("2 ", buffers);
  const PresentBuffersChoice buffersDefaults = presentBuffersChoice("", false, "", false);
  valid = valid && buffersDefaults.valid && buffersDefaults.buffers == 2
      && std::string(buffersDefaults.source) == "default";
  const PresentBuffersChoice buffersCli = presentBuffersChoice("3", true, "2", true);
  valid = valid && buffersCli.valid && buffersCli.buffers == 3
      && std::string(buffersCli.source) == "cli";
  const PresentBuffersChoice buffersEnv = presentBuffersChoice("", false, "3", true);
  valid = valid && buffersEnv.valid && buffersEnv.buffers == 3
      && std::string(buffersEnv.source) == "env";
  const PresentBuffersChoice buffersBadCli = presentBuffersChoice("4", true, "3", true);
  valid = valid && !buffersBadCli.valid && buffersBadCli.buffers == 2;
  const PresentBuffersChoice buffersBadEnv = presentBuffersChoice("", false, "1", true);
  valid = valid && !buffersBadEnv.valid && buffersBadEnv.buffers == 2;
  valid = valid && std::string(presentBuffersWarningText(true))
          == "--present-buffers expects 2|3; using the default 2"
      && std::string(presentBuffersWarningText(false))
          == "ARC_POWER_PRESENT_BUFFERS expects 2|3; using the default 2";

  unsigned interval = 0;
  valid = valid && parseCaptureIntervalMs("0", interval) && interval == 0
      && parseCaptureIntervalMs("1000", interval) && interval == 1000
      && parseCaptureIntervalMs("16", interval) && interval == 16
      && !parseCaptureIntervalMs("1001", interval) && !parseCaptureIntervalMs("-1", interval)
      && !parseCaptureIntervalMs("", interval) && !parseCaptureIntervalMs("10 ", interval);
  const CaptureIntervalChoice intervalDefaults = captureIntervalChoice("", false, "", false);
  valid = valid && intervalDefaults.valid && intervalDefaults.ms == 0
      && std::string(intervalDefaults.source) == "default";
  const CaptureIntervalChoice intervalCli = captureIntervalChoice("16", true, "0", true);
  valid = valid && intervalCli.valid && intervalCli.ms == 16
      && std::string(intervalCli.source) == "cli";
  const CaptureIntervalChoice intervalEnv = captureIntervalChoice("", false, "33", true);
  valid = valid && intervalEnv.valid && intervalEnv.ms == 33
      && std::string(intervalEnv.source) == "env";
  const CaptureIntervalChoice intervalBadCli = captureIntervalChoice("1001", true, "16", true);
  valid = valid && !intervalBadCli.valid && intervalBadCli.ms == 0;
  const CaptureIntervalChoice intervalBadEnv = captureIntervalChoice("", false, "bogus", true);
  valid = valid && !intervalBadEnv.valid && intervalBadEnv.ms == 0;
  valid = valid && std::string(captureIntervalWarningText(true))
          == "--capture-interval-ms expects 0..1000; using the default 0"
      && std::string(captureIntervalWarningText(false))
          == "ARC_POWER_CAPTURE_INTERVAL_MS expects 0..1000; using the default 0";

  // --present-cadence=tick and --present-min-ticks=<1|2>: accepted values,
  // source default, CLI > env, invalid warns and keeps source/2.
  PresentCadence cadence = PresentCadence::Source;
  valid = valid && parsePresentCadence("source", cadence) && cadence == PresentCadence::Source
      && parsePresentCadence("display", cadence) && cadence == PresentCadence::Display
      && parsePresentCadence("tick", cadence) && cadence == PresentCadence::Tick
      && !parsePresentCadence("Tick", cadence) && !parsePresentCadence("tick ", cadence);
  const PresentCadenceChoice cadenceDefaults = presentCadenceChoice("", false, "", false);
  valid = valid && cadenceDefaults.valid && cadenceDefaults.cadence == PresentCadence::Source;
  const PresentCadenceChoice cadenceCli = presentCadenceChoice("tick", true, "display", true);
  valid = valid && cadenceCli.valid && cadenceCli.cadence == PresentCadence::Tick
      && std::string(cadenceCli.source) == "cli";
  const PresentCadenceChoice cadenceEnv = presentCadenceChoice("", false, "tick", true);
  valid = valid && cadenceEnv.valid && cadenceEnv.cadence == PresentCadence::Tick
      && std::string(cadenceEnv.source) == "env";
  const PresentCadenceChoice cadenceBad = presentCadenceChoice("both", true, "tick", true);
  valid = valid && !cadenceBad.valid && cadenceBad.cadence == PresentCadence::Source;
  valid = valid && std::string(presentCadenceWarningText(true))
          == "--present-cadence expects source|display|tick; using the default source"
      && std::string(presentCadenceWarningText(false))
          == "ARC_POWER_PRESENT_CADENCE expects source|display|tick; using the default source"
      && std::string(presentCadenceName(PresentCadence::Tick)) == "tick";

  int minTicks = 0;
  valid = valid && parsePresentMinTicks("1", minTicks) && minTicks == 1
      && parsePresentMinTicks("2", minTicks) && minTicks == 2
      && !parsePresentMinTicks("0", minTicks) && !parsePresentMinTicks("3", minTicks)
      && !parsePresentMinTicks("", minTicks);
  const PresentMinTicksChoice minTicksDefaults = presentMinTicksChoice("", false, "", false);
  valid = valid && minTicksDefaults.valid && minTicksDefaults.minTicks == 2
      && std::string(minTicksDefaults.source) == "default";
  const PresentMinTicksChoice minTicksCli = presentMinTicksChoice("1", true, "2", true);
  valid = valid && minTicksCli.valid && minTicksCli.minTicks == 1
      && std::string(minTicksCli.source) == "cli";
  const PresentMinTicksChoice minTicksEnv = presentMinTicksChoice("", false, "1", true);
  valid = valid && minTicksEnv.valid && minTicksEnv.minTicks == 1
      && std::string(minTicksEnv.source) == "env";
  const PresentMinTicksChoice minTicksBad = presentMinTicksChoice("3", true, "1", true);
  valid = valid && !minTicksBad.valid && minTicksBad.minTicks == 2;
  valid = valid && std::string(presentMinTicksWarningText(true))
          == "--present-min-ticks expects 1|2; using the default 2"
      && std::string(presentMinTicksWarningText(false))
          == "ARC_POWER_PRESENT_MIN_TICKS expects 1|2; using the default 2";

  if (!valid) { error("command parser probe failed"); return false; }
  std::cout << "command-parser-probe PASS presentBuffers=default2-cli3-env3"
      << " captureIntervalMs=default0-cli16-env33 warnings=exact"
      << " presentCadence=source-default-display-tick-cli-over-env"
      << " presentMinTicks=default2-cli1-env1-invalid2" << std::endl;
  return true;
}

// CPU-only probe: pins the CLI-only timestamp format and the disabled form that
// keeps READY/ACTIVE/IDLE parsing byte-identical. It also proves an inherited
// ARC_POWER_LOG_TIMESTAMPS cannot enable the prefix during a managed launch.
// No device is touched; the environment value it reads is restored afterwards.
bool nativeLogTimestampProbe() {
  SYSTEMTIME wall{}; wall.wHour = 12; wall.wMinute = 34; wall.wSecond = 56; wall.wMilliseconds = 789;
  const std::string ready = "READY screen-sharpen-v1";
  bool valid = formatLogTimestamp(wall, 1234) == "[12:34:56.789 +1234ms] ";
  valid = valid && statusText(ready, false, wall, 1234) == ready;
  valid = valid && statusText(ready, true, wall, 1234)
      == "[12:34:56.789 +1234ms] READY screen-sharpen-v1";
  SYSTEMTIME midnight{}; midnight.wHour = 0; midnight.wMinute = 0; midnight.wSecond = 5; midnight.wMilliseconds = 7;
  valid = valid && formatLogTimestamp(midnight, 0) == "[00:00:05.007 +0ms] ";

  wchar_t saved[8]{};
  const DWORD savedLength = GetEnvironmentVariableW(L"ARC_POWER_LOG_TIMESTAMPS", saved, static_cast<DWORD>(std::size(saved)));
  SetEnvironmentVariableW(L"ARC_POWER_LOG_TIMESTAMPS", L"1");
  // The raw environment read still sees the value...
  valid = valid && environmentFlagEnabled(L"ARC_POWER_LOG_TIMESTAMPS");
  // ...but it can never enable the prefix. Only the explicit CLI flag can.
  valid = valid && !timestampPrefixEnabled(false);
  valid = valid && timestampPrefixEnabled(true);
  valid = valid && !g_logTimestampsEnabled;
  if (savedLength && savedLength < std::size(saved)) SetEnvironmentVariableW(L"ARC_POWER_LOG_TIMESTAMPS", saved);
  else SetEnvironmentVariableW(L"ARC_POWER_LOG_TIMESTAMPS", nullptr);

  if (!valid) { error("log-timestamp probe failed"); return false; }
  std::cout << "log-timestamp-probe PASS enabled=\"" << formatLogTimestamp(wall, 1234)
      << "READY screen-sharpen-v1\" disabled=byte-identical env=ignored cli=--log-timestamps" << std::endl;
  return true;
}

// Resolved once in wmain from --asr-fill / ARC_POWER_ASR_FILL / the default.
// stretch is the default: it removes the letterbox bars and both axes still
// enlarge the image, at 11.1% anisotropy for 1440x900 into 1080p.
ThumbnailFill g_asrFill{ThumbnailFill::Stretch};

const char* asrFillName(ThumbnailFill fill) {
  switch (fill) {
    case ThumbnailFill::Stretch: return "stretch";
    case ThumbnailFill::Cover: return "cover";
    default: return "fit";
  }
}

struct AsrFillChoice { bool valid; ThumbnailFill fill; };

// Both the CLI and the environment are advisory: an invalid value warns and
// keeps the stretch default. The CLI wins over the environment.
AsrFillChoice asrFillChoice(std::string_view cli, bool cliPresent, std::string_view env, bool envPresent) {
  const auto parse = [](std::string_view text, ThumbnailFill& fill) {
    if (text == "fit") { fill = ThumbnailFill::Fit; return true; }
    if (text == "stretch") { fill = ThumbnailFill::Stretch; return true; }
    if (text == "cover") { fill = ThumbnailFill::Cover; return true; }
    return false;
  };
  ThumbnailFill fill = ThumbnailFill::Stretch;
  if (cliPresent) return {parse(cli, fill), fill};
  if (envPresent) return {parse(env, fill), fill};
  return {true, fill};
}

const char* asrFillWarningText(bool cliPresent) {
  return cliPresent ? "--asr-fill expects fit|stretch|cover; using stretch"
                    : "ARC_POWER_ASR_FILL expects fit|stretch|cover; using stretch";
}

// The GPU presenter draws the image through a viewport, so it cannot express
// cover's negative origin (a crop). Window capture keeps fit geometry there and
// says so once; stretch and fit are exact on every route.
ThumbnailFill gpuAsrFill() {
  return g_asrFill == ThumbnailFill::Cover ? ThumbnailFill::Fit : g_asrFill;
}

// The overlay's own rects are output-local; pointer geometry stays in screen
// pixels like every other cursor coordinate.
RECT outputLocalRect(const RECT& rect, const RECT& output) {
  RECT local = rect;
  OffsetRect(&local, -output.left, -output.top);
  return local;
}

ThumbnailPointerMap probeThumbnailMap() {
  return ThumbnailPointerMap::fit({0, 0, 1920, 1080}, {240, 66, 1680, 966});
}

bool thumbnailMappingProbe() {
  const auto map = probeThumbnailMap();
  const RECT fitted{96, 0, 1824, 1080};
  const auto leftMonitor = ThumbnailPointerMap::fit({-1920, 0, 0, 1080}, {-1680, 66, -240, 966});
  POINT client{};
  return EqualRect(&map.image, &fitted)
      && !map.toClient({95, 540}, client) && !map.toClient({1824, 540}, client)
      && map.toClient({96, 0}, client) && client.x == 0 && client.y == 0
      && map.toClient({1823, 1079}, client) && client.x == 1439 && client.y == 899
      && map.toClient({960, 540}, client) && client.x == 720 && client.y == 450
      && map.toClient({240, 66}, client) && client.x == 120 && client.y == 55
      && leftMonitor.toClient({-1440, 300}, client) && client.x == 320 && client.y == 250
      && map.toClient({1919, 1080}, client, true) && client.x == 1439 && client.y == 899;
}

// The three fills of the same 1440x900 client on a 1920x1080 output. One
// geometry supplies the image, the visible band, the host region and both
// per-axis scales, so a mismatch between the picture and the pointer shows up
// here instead of in a live game.
bool thumbnailFillMappingProbe() {
  const RECT output{0, 0, 1920, 1080}, source{240, 66, 1680, 966};
  const auto fit = ThumbnailPointerMap::fill(ThumbnailFill::Fit, output, source);
  const auto stretch = ThumbnailPointerMap::fill(ThumbnailFill::Stretch, output, source);
  const auto cover = ThumbnailPointerMap::fill(ThumbnailFill::Cover, output, source);
  const RECT fitted{96, 0, 1824, 1080}, stretched{0, 0, 1920, 1080}, covered{0, -60, 1920, 1140};
  const RECT fitHit = fit.hitRegion(), stretchHit = stretch.hitRegion(), coverHit = cover.hitRegion();
  POINT client{};
  const auto mapsTo = [&](const ThumbnailPointerMap& map, POINT hotspot, LONG x, LONG y) {
    POINT mapped{};
    return map.toClient(hotspot, mapped) && mapped.x == x && mapped.y == y;
  };
  const auto roundTrips = [](const ThumbnailPointerMap& map) {
    for (const POINT hotspot : {POINT{0, 0}, POINT{1919, 1079}, POINT{480, 300}, POINT{960, 540}, POINT{1234, 777}}) {
      // A point the fill rejects (a letterbox bar, a cropped band) has no
      // client position to round-trip through.
      if (!PtInRect(&map.visible, hotspot)) continue;
      POINT mapped{};
      if (!map.toClient(hotspot, mapped)) return false;
      const POINT back = map.toImage(mapped);
      if (std::abs(back.x - hotspot.x) > 1 || std::abs(back.y - hotspot.y) > 1) return false;
    }
    return true;
  };
  bool valid = EqualRect(&fit.image, &fitted) && EqualRect(&fit.visible, &fitted) && EqualRect(&fitHit, &fitted)
      && std::abs(fit.scaleX - 1.2) < 1e-9 && std::abs(fit.scaleY - 1.2) < 1e-9
      && EqualRect(&stretch.image, &stretched) && EqualRect(&stretch.visible, &output) && EqualRect(&stretchHit, &output)
      && std::abs(stretch.scaleX - 4.0 / 3.0) < 1e-9 && std::abs(stretch.scaleY - 6.0 / 5.0) < 1e-9
      && EqualRect(&cover.image, &covered) && EqualRect(&cover.visible, &output) && EqualRect(&coverHit, &output)
      && std::abs(cover.scaleX - 4.0 / 3.0) < 1e-9 && std::abs(cover.scaleY - 4.0 / 3.0) < 1e-9;
  // Stretch: the whole output, sx=4/3 and sy=6/5, no bars and no crop.
  valid = valid && mapsTo(stretch, {0, 0}, 0, 0) && mapsTo(stretch, {1919, 1079}, 1439, 899)
      && mapsTo(stretch, {480, 300}, 360, 250) && mapsTo(stretch, {960, 540}, 720, 450)
      && !stretch.toClient({1919, 1081}, client);
  // Cover: uniform 4/3, cropped to the output, so client rows are [45,855).
  valid = valid && mapsTo(cover, {0, 0}, 0, 45) && mapsTo(cover, {1919, 1079}, 1439, 854)
      && mapsTo(cover, {480, 300}, 360, 270)
      && !cover.toClient({480, -1}, client) && !cover.toClient({480, 1080}, client)
      && !cover.toClient({480, -30}, client)
      && !cover.toClient({480, 1140}, client);
  valid = valid && roundTrips(fit) && roundTrips(stretch) && roundTrips(cover);
  return valid;
}

// --asr-fill parsing: the default is stretch, the CLI wins over the
// environment, and a bad value warns instead of failing a managed launch.
bool asrFillSettingProbe() {
  const auto accepts = [](const char* cli, bool cliPresent, const char* env, bool envPresent, ThumbnailFill expected) {
    const AsrFillChoice choice = asrFillChoice(cli, cliPresent, env, envPresent);
    return choice.valid && choice.fill == expected;
  };
  const AsrFillChoice invalidCli = asrFillChoice("bogus", true, "cover", true);
  const AsrFillChoice invalidEnv = asrFillChoice("", false, "bogus", true);
  return accepts("fit", true, "cover", true, ThumbnailFill::Fit)
      && accepts("stretch", true, "fit", true, ThumbnailFill::Stretch)
      && accepts("cover", true, "", false, ThumbnailFill::Cover)
      && accepts("", false, "cover", true, ThumbnailFill::Cover)
      && accepts("", false, "", false, ThumbnailFill::Stretch)
      && !invalidCli.valid && invalidCli.fill == ThumbnailFill::Stretch
      && !invalidEnv.valid && invalidEnv.fill == ThumbnailFill::Stretch
      && std::string(asrFillWarningText(true)) == "--asr-fill expects fit|stretch|cover; using stretch"
      && std::string(asrFillWarningText(false)) == "ARC_POWER_ASR_FILL expects fit|stretch|cover; using stretch"
      && std::string(asrFillName(ThumbnailFill::Cover)) == "cover"
      && std::string(asrFillName(ThumbnailFill::Fit)) == "fit";
}

bool thumbnailStaleGeometryProbe() {
  const HWND game = reinterpret_cast<HWND>(static_cast<uintptr_t>(1));
  auto map = probeThumbnailMap();
  RECT live = map.source;
  auto sample = [&](RECT& result) { result = live; return true; };
  bool moveDuringConversion = true;
  auto convert = [&](POINT, POINT& point, bool) {
    if (moveDuringConversion) { OffsetRect(&live, 100, 0); moveDuringConversion = false; }
    point.x -= live.left; point.y -= live.top;
    return game;
  };
  MouseEvent event{};
  auto click = [&] { return thumbnailMouseEvent(map, {480, 300}, false, game, 42,
      WM_LBUTTONDOWN, MK_LBUTTON, sample, convert, event); };
  if (click() || click()) return false; // moved during conversion; stale on entry
  map = ThumbnailPointerMap::fit({0, 0, 1920, 1080}, live);
  return click() && event.lparam == MAKELPARAM(320, 250);
}

// --------------------------------------------------------- DWM fill probe
// Does DWM letterbox a thumbnail whose destination is the whole output, or
// stretch it? The two independent reviews disagreed and the documentation does
// not settle it, so measure it: a patterned 1440x900 source, a full-output
// destination, and the host's own pixels read back from the screen. No game,
// no overlay, no capture of anyone else's window; the two windows live for a
// fraction of a second and are always destroyed.
constexpr wchar_t kDwmFillSourceClass[] = L"ArcPowerDwmFillProbeSourceV1";
constexpr wchar_t kDwmFillHostClass[] = L"ArcPowerDwmFillProbeHostV1";

LRESULT CALLBACK dwmFillSourceProc(HWND hwnd, UINT message, WPARAM wparam, LPARAM lparam) {
  if (message == WM_ERASEBKGND) return 1;
  if (message != WM_PAINT) return DefWindowProcW(hwnd, message, wparam, lparam);
  PAINTSTRUCT paint{};
  HDC dc = BeginPaint(hwnd, &paint);
  RECT client{};
  GetClientRect(hwnd, &client);
  HBRUSH black = CreateSolidBrush(RGB(0, 0, 0));
  FillRect(dc, &client, black);
  DeleteObject(black);
  // Different spacings per axis make stretch, letterbox and crop separable:
  // 144 px becomes 192 stretched or 172.8 letterboxed, 90 px becomes 108
  // stretched or 120 cropped.
  HPEN pen = CreatePen(PS_SOLID, 1, RGB(255, 0, 255));
  HGDIOBJ previous = SelectObject(dc, pen);
  for (int x = 0; x < client.right; x += 144) { MoveToEx(dc, x, 0, nullptr); LineTo(dc, x, client.bottom); }
  for (int y = 0; y < client.bottom; y += 90) { MoveToEx(dc, 0, y, nullptr); LineTo(dc, client.right, y); }
  SelectObject(dc, previous);
  DeleteObject(pen);
  EndPaint(hwnd, &paint);
  return 0;
}

LRESULT CALLBACK dwmFillHostProc(HWND hwnd, UINT message, WPARAM wparam, LPARAM lparam) {
  return DefWindowProcW(hwnd, message, wparam, lparam);
}

// Lines of the probe pattern inside the captured host pixels. A pattern line
// spans the whole image, so it is found by counting matching pixels per column
// and per row: foreign magenta content does not reach half the image.
struct DwmFillLines { std::vector<int> columns, rows; size_t patternPixels{}; };

std::vector<int> dwmFillRunCentres(const std::vector<int>& hits, int threshold) {
  std::vector<int> centres;
  int run = -1;
  for (int i = 0; i <= static_cast<int>(hits.size()); ++i) {
    const bool line = i < static_cast<int>(hits.size()) && hits[static_cast<size_t>(i)] >= threshold;
    if (line && run < 0) run = i;
    if (!line && run >= 0) { centres.push_back((run + i - 1) / 2); run = -1; }
  }
  return centres;
}

DwmFillLines dwmFillLines(const std::vector<DWORD>& pixels, int width, int height) {
  std::vector<int> columnHits(static_cast<size_t>(width), 0), rowHits(static_cast<size_t>(height), 0);
  DwmFillLines lines;
  for (int y = 0; y < height; ++y) {
    const DWORD* row = &pixels[static_cast<size_t>(y) * width];
    for (int x = 0; x < width; ++x) {
      const DWORD pixel = row[x];
      const int red = (pixel >> 16) & 255, green = (pixel >> 8) & 255, blue = pixel & 255;
      if (red > 150 && green < 110 && blue > 150) {
        ++columnHits[static_cast<size_t>(x)];
        ++rowHits[static_cast<size_t>(y)];
        ++lines.patternPixels;
      }
    }
  }
  lines.columns = dwmFillRunCentres(columnHits, height / 2);
  lines.rows = dwmFillRunCentres(rowHits, width / 2);
  return lines;
}

double dwmFillSpacing(const std::vector<int>& centres) {
  if (centres.size() < 2) return 0.0;
  std::vector<int> gaps;
  for (size_t i = 1; i < centres.size(); ++i) gaps.push_back(centres[i] - centres[i - 1]);
  std::sort(gaps.begin(), gaps.end());
  return static_cast<double>(gaps[gaps.size() / 2]);
}

bool nativeDwmFillProbe() {
  const int sourceWidth = 1440, sourceHeight = 900;
  const int outputWidth = GetSystemMetrics(SM_CXSCREEN);
  const int outputHeight = GetSystemMetrics(SM_CYSCREEN);
  if (outputWidth <= 0 || outputHeight <= 0 || outputWidth < sourceWidth || outputHeight < sourceHeight) {
    error("dwm fill probe needs an output at least as large as its 1440x900 test source");
    return false;
  }
  WNDCLASSEXW sourceClass{sizeof(sourceClass)};
  sourceClass.style = 0;
  sourceClass.lpfnWndProc = dwmFillSourceProc;
  sourceClass.hInstance = GetModuleHandleW(nullptr);
  sourceClass.hbrBackground = nullptr;
  sourceClass.lpszClassName = kDwmFillSourceClass;
  WNDCLASSEXW hostClass{sizeof(hostClass)};
  hostClass.style = 0;
  hostClass.lpfnWndProc = dwmFillHostProc;
  hostClass.hInstance = GetModuleHandleW(nullptr);
  hostClass.hCursor = LoadCursorW(nullptr, MAKEINTRESOURCEW(32512));
  hostClass.lpszClassName = kDwmFillHostClass;
  if (!RegisterClassExW(&sourceClass) || !RegisterClassExW(&hostClass)) {
    error("dwm fill probe could not register its test window classes");
    return false;
  }
  HWND source = nullptr, host = nullptr;
  HTHUMBNAIL thumbnail = nullptr;
  HDC screen = nullptr, memory = nullptr;
  HBITMAP bitmap = nullptr;
  std::vector<DWORD> pixels;
  DwmFillLines lines;
  auto cleanup = [&] {
    if (thumbnail) DwmUnregisterThumbnail(thumbnail);
    if (bitmap) DeleteObject(bitmap);
    if (memory) DeleteDC(memory);
    if (screen) ReleaseDC(nullptr, screen);
    if (host && IsWindow(host)) DestroyWindow(host);
    if (source && IsWindow(source)) DestroyWindow(source);
    UnregisterClassW(kDwmFillHostClass, GetModuleHandleW(nullptr));
    UnregisterClassW(kDwmFillSourceClass, GetModuleHandleW(nullptr));
  };
  source = CreateWindowExW(WS_EX_TOOLWINDOW, kDwmFillSourceClass, L"",
      WS_POPUP, 0, 0, sourceWidth, sourceHeight, nullptr, nullptr, GetModuleHandleW(nullptr), nullptr);
  host = CreateWindowExW(WS_EX_TOPMOST | WS_EX_NOACTIVATE | WS_EX_TOOLWINDOW | WS_EX_LAYERED, kDwmFillHostClass, L"",
      WS_POPUP, 0, 0, outputWidth, outputHeight, nullptr, nullptr, GetModuleHandleW(nullptr), nullptr);
  if (!source || !host) { error("dwm fill probe could not create its test windows"); cleanup(); return false; }
  if (!SetLayeredWindowAttributes(host, 0, 255, LWA_ALPHA) || !SetWindowDisplayAffinity(host, WDA_NONE)) {
    error("dwm fill probe could not prepare its host window"); cleanup(); return false;
  }
  ShowWindow(source, SW_SHOWNA);
  RedrawWindow(source, nullptr, nullptr, RDW_INVALIDATE | RDW_UPDATENOW | RDW_ALLCHILDREN);
  if (!SetWindowPos(host, HWND_TOPMOST, 0, 0, outputWidth, outputHeight,
          SWP_NOACTIVATE | SWP_SHOWWINDOW | SWP_FRAMECHANGED)) {
    error("dwm fill probe could not show its host window"); cleanup(); return false;
  }
  HRESULT registered = DwmRegisterThumbnail(host, source, &thumbnail);
  if (FAILED(registered) || !thumbnail) {
    error("dwm fill probe could not register its thumbnail (HRESULT " + std::to_string(static_cast<unsigned long>(registered)) + ")");
    cleanup(); return false;
  }
  DWM_THUMBNAIL_PROPERTIES properties{};
  properties.dwFlags = DWM_TNP_RECTDESTINATION | DWM_TNP_OPACITY | DWM_TNP_VISIBLE | DWM_TNP_SOURCECLIENTAREAONLY;
  properties.rcDestination = RECT{0, 0, outputWidth, outputHeight};
  properties.opacity = 255;
  properties.fVisible = TRUE;
  properties.fSourceClientAreaOnly = TRUE;
  if (FAILED(DwmUpdateThumbnailProperties(thumbnail, &properties))) {
    error("dwm fill probe could not set its thumbnail destination");
    cleanup(); return false;
  }
  DwmFlush();
  for (int settle = 0; settle < 25; ++settle) {
    MSG message{};
    while (PeekMessageW(&message, nullptr, 0, 0, PM_REMOVE)) {
      TranslateMessage(&message);
      DispatchMessageW(&message);
    }
    Sleep(10);
  }
  DwmFlush();

  BITMAPINFO info{};
  info.bmiHeader.biSize = sizeof(BITMAPINFOHEADER);
  info.bmiHeader.biWidth = outputWidth;
  info.bmiHeader.biHeight = -outputHeight; // top-down rows
  info.bmiHeader.biPlanes = 1;
  info.bmiHeader.biBitCount = 32;
  info.bmiHeader.biCompression = BI_RGB;
  screen = GetDC(nullptr);
  void* bits = nullptr;
  if (screen) bitmap = CreateDIBSection(screen, &info, DIB_RGB_COLORS, &bits, nullptr, 0);
  memory = screen ? CreateCompatibleDC(screen) : nullptr;
  HGDIOBJ previous = (memory && bitmap) ? SelectObject(memory, bitmap) : nullptr;
  const bool copied = previous && previous != HGDI_ERROR && bits
      && BitBlt(memory, 0, 0, outputWidth, outputHeight, screen, 0, 0, SRCCOPY | CAPTUREBLT);
  GdiFlush();
  if (copied) {
    pixels.assign(static_cast<DWORD*>(bits), static_cast<DWORD*>(bits) + static_cast<size_t>(outputWidth) * outputHeight);
    lines = dwmFillLines(pixels, outputWidth, outputHeight);
  }
  if (previous && previous != HGDI_ERROR) SelectObject(memory, previous);
  cleanup();

  if (!copied || lines.columns.size() < 3 || lines.rows.size() < 3) {
    // Report what the screen actually held: a black or foreign capture means
    // the desktop did not compose this probe's windows, not that DWM letterboxed.
    std::cout << "INFO DWM_FILL result=unmeasured copied=" << (copied ? 1 : 0)
        << " pixels=" << pixels.size() << " patternPixels=" << lines.patternPixels
        << " columns=" << lines.columns.size() << " rows=" << lines.rows.size()
        << " host=" << outputWidth << "x" << outputHeight << std::endl;
    error("dwm fill probe could not read a composed pattern back from its host window");
    return false;
  }
  const double columnSpacing = dwmFillSpacing(lines.columns);
  const double rowSpacing = dwmFillSpacing(lines.rows);
  const double firstColumn = lines.columns.front(), firstRow = lines.rows.front();
  // Expected spacings for this fill of this output.
  const double stretchX = 144.0 * outputWidth / sourceWidth;
  const double stretchY = 90.0 * outputHeight / sourceHeight;
  const double uniformScale = (std::min)(static_cast<double>(outputWidth) / sourceWidth,
                                         static_cast<double>(outputHeight) / sourceHeight);
  const double fitX = 144.0 * uniformScale, fitY = 90.0 * uniformScale;
  const double coverScale = (std::max)(static_cast<double>(outputWidth) / sourceWidth,
                                       static_cast<double>(outputHeight) / sourceHeight);
  const double coverX = 144.0 * coverScale, coverY = 90.0 * coverScale;
  const auto nearValue = [](double actual, double expected) { return std::abs(actual - expected) <= 3.0; };
  const char* verdict = "inconclusive";
  if (nearValue(columnSpacing, stretchX) && nearValue(rowSpacing, stretchY) && firstColumn <= 3 && firstRow <= 3)
    verdict = "stretched";
  else if (nearValue(columnSpacing, fitX) && nearValue(rowSpacing, fitY) && std::abs(firstColumn - (outputWidth - sourceWidth * uniformScale) / 2.0) <= 3.0)
    verdict = "letterboxed";
  else if (nearValue(columnSpacing, coverX) && nearValue(rowSpacing, coverY))
    verdict = "cropped";
  std::cout << "INFO DWM_FILL result=" << verdict
      << " source=" << sourceWidth << "x" << sourceHeight
      << " destination=" << outputWidth << "x" << outputHeight
      << " columnSpacing=" << columnSpacing
      << " rowSpacing=" << rowSpacing
      << " firstColumn=" << firstColumn
      << " firstRow=" << firstRow
      << " lines=" << lines.columns.size() << "x" << lines.rows.size()
      << " expectedStretch=" << stretchX << "x" << stretchY
      << " expectedLetterbox=" << fitX << "x" << fitY
      << " expectedCover=" << coverX << "x" << coverY
      << std::endl;
  if (std::string(verdict) == "inconclusive") {
    error("dwm fill probe measured a mapping that is neither stretch, letterbox nor cover");
    return false;
  }
  return true;
}

// ------------------------------------------------------- cursor intent probe
// The desktop cannot answer "does the game want a pointer?" because this host's
// own blank keeps GetCursorInfo showing a handle. A fake game window, on its own
// thread, answers WM_SETCURSOR the way a game does: TRUE after setting its own
// shape, FALSE when it wants the default or none. No game, overlay or capture is
// involved; the window is hidden and destroyed.
constexpr wchar_t kCursorProbeGameClass[] = L"ArcPowerCursorProbeGameV1";

struct CursorProbeGame {
  std::atomic<HWND> hwnd{nullptr};
  std::atomic<bool> wantsPointer{true};
  std::atomic<bool> hide{false};
  std::atomic<bool> stalled{false};
  std::atomic<HCURSOR> shape{nullptr};
  std::atomic<unsigned> asked{0};
  std::thread thread;

  static LRESULT CALLBACK proc(HWND window, UINT message, WPARAM wparam, LPARAM lparam) {
    if (message == WM_NCCREATE) SetWindowLongPtrW(window, GWLP_USERDATA,
        reinterpret_cast<LONG_PTR>(reinterpret_cast<CREATESTRUCTW*>(lparam)->lpCreateParams));
    auto* self = reinterpret_cast<CursorProbeGame*>(GetWindowLongPtrW(window, GWLP_USERDATA));
    if (message == WM_SETCURSOR) {
      if (!self) return FALSE;
      ++self->asked;
      if (self->stalled.load()) Sleep(300); // busy past the host's timeout
      if (!self->wantsPointer.load()) return FALSE; // the default or none
      if (self->hide.load()) { SetCursor(nullptr); return TRUE; } // hidden, not a shape
      if (const HCURSOR drawn = self->shape.load()) SetCursor(drawn);
      return TRUE; // the game set its own cursor
    }
    if (message == WM_DESTROY) { PostQuitMessage(0); return 0; }
    return DefWindowProcW(window, message, wparam, lparam);
  }
  bool start() {
    thread = std::thread([this] {
      WNDCLASSEXW wc{sizeof(wc)};
      wc.lpfnWndProc = proc; wc.hInstance = GetModuleHandleW(nullptr); wc.lpszClassName = kCursorProbeGameClass;
      if (!RegisterClassExW(&wc) && GetLastError() != ERROR_CLASS_ALREADY_EXISTS) { PostQuitMessage(0); return; }
      const HWND created = CreateWindowExW(0, kCursorProbeGameClass, L"", WS_POPUP, 0, 0, 1, 1,
          HWND_MESSAGE, nullptr, wc.hInstance, this);
      if (!created) { PostQuitMessage(0); return; }
      hwnd = created;
      MSG message{};
      while (GetMessageW(&message, nullptr, 0, 0) > 0) { TranslateMessage(&message); DispatchMessageW(&message); }
    });
    for (int attempt = 0; attempt < 2000 && !hwnd.load(); ++attempt) Sleep(1);
    return hwnd.load() != nullptr;
  }
  void stop() {
    if (HWND window = hwnd.load()) PostMessageW(window, WM_CLOSE, 0, 0);
    if (thread.joinable()) thread.join();
  }
  ~CursorProbeGame() { stop(); }
};

constexpr wchar_t kCursorProbeOwnerClass[] = L"ArcPowerCursorProbeOwnerV1";
LRESULT CALLBACK cursorProbeOwnerProc(HWND hwnd, UINT message, WPARAM wparam, LPARAM lparam) {
  if (message == WM_SETCURSOR) return TRUE; // never overwrite the probe's chosen cursor
  return DefWindowProcW(hwnd, message, wparam, lparam);
}
void cursorProbePump(int ms) {
  MSG message{};
  const auto deadline = std::chrono::steady_clock::now() + std::chrono::milliseconds(ms);
  while (std::chrono::steady_clock::now() < deadline) {
    while (PeekMessageW(&message, nullptr, 0, 0, PM_REMOVE)) {
      TranslateMessage(&message);
      DispatchMessageW(&message);
    }
    Sleep(2);
  }
}
bool cursorProbeWaitGlobal(HCURSOR expected, int timeoutMs = 600) {
  const auto deadline = std::chrono::steady_clock::now() + std::chrono::milliseconds(timeoutMs);
  while (std::chrono::steady_clock::now() < deadline) {
    cursorProbePump(5);
    CURSORINFO info{sizeof(info)};
    if (GetCursorInfo(&info) && info.flags == CURSOR_SHOWING && info.hCursor == expected) return true;
  }
  return false;
}
bool cursorProbeWaitHidden(int timeoutMs = 600) {
  const auto deadline = std::chrono::steady_clock::now() + std::chrono::milliseconds(timeoutMs);
  while (std::chrono::steady_clock::now() < deadline) {
    cursorProbePump(5);
    CURSORINFO info{sizeof(info)};
    if (GetCursorInfo(&info) && info.flags == 0 && info.hCursor == nullptr) return true;
  }
  return false;
}
bool createCursorProbeOwner(HWND& owner) {
  owner = nullptr;
  WNDCLASSW wc{};
  wc.lpfnWndProc = cursorProbeOwnerProc;
  wc.hInstance = GetModuleHandleW(nullptr);
  wc.hCursor = LoadCursorW(nullptr, MAKEINTRESOURCEW(32512));
  wc.lpszClassName = kCursorProbeOwnerClass;
  if (!RegisterClassW(&wc) && GetLastError() != ERROR_CLASS_ALREADY_EXISTS) return false;
  POINT point{};
  if (!GetCursorPos(&point)) return false;
  const int size = 64;
  owner = CreateWindowExW(WS_EX_TOPMOST | WS_EX_TOOLWINDOW | WS_EX_NOACTIVATE, kCursorProbeOwnerClass,
      L"", WS_POPUP | WS_VISIBLE, point.x - size / 2, point.y - size / 2, size, size,
      nullptr, nullptr, wc.hInstance, nullptr);
  if (!owner) return false;
  ShowWindow(owner, SW_SHOWNA);
  SetWindowPos(owner, HWND_TOPMOST, point.x - size / 2, point.y - size / 2, size, size,
      SWP_NOACTIVATE | SWP_SHOWWINDOW);
  cursorProbePump(50);
  POINT now{};
  return GetCursorPos(&now) && WindowFromPoint(now) == owner;
}

struct CursorProbeForeign {
  std::atomic<HWND> hwnd{nullptr};
  std::atomic<bool> ready{false};
  std::atomic<bool> quit{false};
  std::thread thread;
  static LRESULT CALLBACK proc(HWND h, UINT message, WPARAM wparam, LPARAM lparam) {
    if (message == WM_SETCURSOR) {
      SetCursor(LoadCursorW(nullptr, MAKEINTRESOURCEW(32515)));
      return TRUE;
    }
    if (message == WM_CLOSE) { DestroyWindow(h); return 0; }
    return DefWindowProcW(h, message, wparam, lparam);
  }
  bool start(POINT point) {
    thread = std::thread([this, point] {
      WNDCLASSW wc{};
      wc.lpfnWndProc = proc; wc.hInstance = GetModuleHandleW(nullptr);
      wc.hCursor = LoadCursorW(nullptr, MAKEINTRESOURCEW(32515));
      wc.lpszClassName = L"ArcPowerCursorProbeForeignV1";
      if (!RegisterClassW(&wc) && GetLastError() != ERROR_CLASS_ALREADY_EXISTS) return;
      const int size = 64;
      const HWND created = CreateWindowExW(WS_EX_TOPMOST | WS_EX_TOOLWINDOW | WS_EX_NOACTIVATE,
          wc.lpszClassName, L"", WS_POPUP | WS_VISIBLE, point.x - size / 2, point.y - size / 2,
          size, size, nullptr, nullptr, wc.hInstance, nullptr);
      if (!created) return;
      hwnd = created;
      ShowWindow(created, SW_SHOWNA);
      SetCursor(LoadCursorW(nullptr, MAKEINTRESOURCEW(32515)));
      ready = true;
      MSG message{};
      while (!quit.load()) {
        while (PeekMessageW(&message, nullptr, 0, 0, PM_REMOVE)) {
          TranslateMessage(&message);
          DispatchMessageW(&message);
        }
        Sleep(1);
      }
      if (IsWindow(created)) DestroyWindow(created);
    });
    for (int attempt = 0; attempt < 2000 && !ready.load(); ++attempt) Sleep(1);
    return hwnd.load() != nullptr;
  }
  void stop() {
    quit = true;
    if (thread.joinable()) thread.join();
  }
};

bool thumbnailCursorProbe() {
  const auto arrow = LoadCursorW(nullptr, MAKEINTRESOURCEW(32512));
  const auto waitCursor = LoadCursorW(nullptr, MAKEINTRESOURCEW(32514));
  const auto cross = LoadCursorW(nullptr, MAKEINTRESOURCEW(32515));
  const auto wc = ThumbnailAsrRuntime::hostClass();
  if (!wc.hCursor || wc.hCursor != arrow || !(wc.style & CS_DBLCLKS)) return false;
  const auto blank = thumbnailBlankCursor();
  const auto blankAlt = thumbnailBlankCursorAlt();
  if (!blank || blank == arrow || !blankAlt || blankAlt == blank || blankAlt == arrow) return false;
  // Explicit IDC_ARROW (0x10003), never IDC_WAIT (the host busy ring 0x10007).
  if (!arrow || !waitCursor || arrow == waitCursor) return false;
  ICONINFO icon{};
  if (!GetIconInfo(blank, &icon)) return false;
  const bool blankShape = icon.xHotspot == 0 && icon.yHotspot == 0 && icon.hbmMask && icon.hbmColor;
  if (icon.hbmColor) DeleteObject(icon.hbmColor);
  if (icon.hbmMask) DeleteObject(icon.hbmMask);
  // GetCursorInfo tri-state.
  const HCURSOR shapes[] = {arrow, nullptr, blank};
  const auto hiddenSample = thumbnailCursorSample(0, nullptr, blank);
  const auto blankSample = thumbnailCursorSample(CURSOR_SHOWING, blank, blank);
  const auto nullSample = thumbnailCursorSample(CURSOR_SHOWING, nullptr, blank);
  const auto suppressedSample = thumbnailCursorSample(CURSOR_SUPPRESSED, arrow, blank);
  const auto shapeSample = thumbnailCursorSample(CURSOR_SHOWING, arrow, blank);
  const bool shapeOnly = hiddenSample.kind == ThumbnailShapeKind::Hidden
      && blankSample.kind == ThumbnailShapeKind::Uninformative
      && nullSample.kind == ThumbnailShapeKind::Uninformative
      && suppressedSample.kind == ThumbnailShapeKind::Uninformative
      && shapeSample.kind == ThumbnailShapeKind::Shape && shapeSample.shape == arrow;
  // Host-cursor samples are ignored (blank, alternate blank, snapshot, arrow).
  const HCURSOR gameShape = reinterpret_cast<HCURSOR>(CopyIcon(arrow));
  const bool sampleFilterOk = gameShape &&
      thumbnailHostSample({ThumbnailShapeKind::Shape, arrow}, blank, blankAlt, arrow, arrow, arrow).kind ==
          ThumbnailShapeKind::Uninformative
      && thumbnailHostSample({ThumbnailShapeKind::Shape, blank}, blank, blankAlt, arrow, arrow, arrow).kind ==
          ThumbnailShapeKind::Uninformative
      && thumbnailHostSample({ThumbnailShapeKind::Shape, blankAlt}, blank, blankAlt, arrow, arrow, arrow).kind ==
          ThumbnailShapeKind::Uninformative
      && thumbnailHostSample({ThumbnailShapeKind::Shape, arrow}, blank, blankAlt, arrow, gameShape, arrow).kind ==
          ThumbnailShapeKind::Uninformative
      && thumbnailHostSample({ThumbnailShapeKind::Shape, gameShape}, blank, blankAlt, arrow, arrow, arrow).kind ==
          ThumbnailShapeKind::Shape
      && thumbnailHostSample({ThumbnailShapeKind::Hidden, nullptr}, blank, blankAlt, arrow, arrow, arrow).kind ==
          ThumbnailShapeKind::Hidden;

  // ------------------------------------------------ three-mode host policy
  bool authorityOk = true;
  {
    HCURSOR shapeOut{};
    ThumbnailCursorAuthority authority;
    ThumbnailCursorFrame frame = authority.frame(gameShape, false, shapeOut);
    authorityOk = authorityOk && frame.visibleFallback() && !frame.blank() && shapeOut == nullptr;
    // Timeout with no observation keeps visible fallback, never Hidden.
    authority.observe({false, false}, {ThumbnailShapeKind::Hidden, nullptr});
    frame = authority.frame(gameShape, false, shapeOut);
    authorityOk = authorityOk && frame.visibleFallback() && shapeOut == nullptr;
    // FALSE + no hidden signal -> Sprite(snapshot/system arrow).
    authority.observe({true, false}, {ThumbnailShapeKind::Uninformative, nullptr});
    frame = authority.frame(gameShape, false, shapeOut);
    authorityOk = authorityOk && frame.sprite && !frame.hidden && frame.blank() && shapeOut == gameShape;
    // FALSE + positive hidden signal -> Hidden (blank, no sprite).
    frame = authority.frame(gameShape, true, shapeOut);
    authorityOk = authorityOk && !frame.sprite && frame.hidden && frame.blank() && shapeOut == nullptr;
    // Hidden clears when the signal clears.
    frame = authority.frame(gameShape, false, shapeOut);
    authorityOk = authorityOk && frame.sprite && frame.blank() && shapeOut == gameShape;
    // TRUE + Shape -> Sprite(shape).
    authority.observe({true, true}, {ThumbnailShapeKind::Shape, gameShape});
    frame = authority.frame(gameShape, false, shapeOut);
    authorityOk = authorityOk && frame.sprite && !frame.hidden && shapeOut == gameShape;
    // TRUE + Hidden -> Hidden.
    authority.observe({true, true}, {ThumbnailShapeKind::Hidden, nullptr});
    frame = authority.frame(gameShape, false, shapeOut);
    authorityOk = authorityOk && !frame.sprite && frame.hidden && frame.blank() && shapeOut == nullptr;
    // TRUE + Uninformative keeps the previous frame (Hidden stays Hidden).
    authority.observe({true, true}, {ThumbnailShapeKind::Uninformative, nullptr});
    frame = authority.frame(gameShape, false, shapeOut);
    authorityOk = authorityOk && !frame.sprite && frame.hidden && shapeOut == nullptr;
    // Timeout after a Sprite keeps the sprite even if hidden signal flips.
    ThumbnailCursorAuthority keep;
    keep.observe({true, true}, {ThumbnailShapeKind::Shape, gameShape});
    frame = keep.frame(gameShape, false, shapeOut);
    keep.observe({false, false}, {ThumbnailShapeKind::Hidden, nullptr});
    frame = keep.frame(gameShape, true, shapeOut);
    authorityOk = authorityOk && frame.sprite && !frame.hidden && shapeOut == gameShape;
    // First TRUE+Uninformative uses the arm snapshot.
    ThumbnailCursorAuthority first;
    first.observe({true, true}, {ThumbnailShapeKind::Uninformative, nullptr});
    frame = first.frame(gameShape, false, shapeOut);
    authorityOk = authorityOk && frame.sprite && !frame.hidden && shapeOut == gameShape;
    // First TRUE+Uninformative without any shape -> Hidden.
    ThumbnailCursorAuthority noSnapshot;
    noSnapshot.observe({true, true}, {ThumbnailShapeKind::Uninformative, nullptr});
    frame = noSnapshot.frame(nullptr, false, shapeOut);
    authorityOk = authorityOk && !frame.sprite && frame.hidden && frame.blank() && shapeOut == nullptr;
    // FALSE uses the snapshot even when a game shape was seen before.
    authority.observe({true, false}, {ThumbnailShapeKind::Uninformative, nullptr});
    frame = authority.frame(gameShape, false, shapeOut);
    authorityOk = authorityOk && frame.sprite && shapeOut == gameShape;
  }

  // Host commit: Sprite needs draw success; Hidden installs only the blank.
  bool commitOk = true;
  {
    auto sprite = thumbnailHostCommit({true, false}, gameShape, blank, true);
    auto notDrawn = thumbnailHostCommit({true, false}, gameShape, blank, false);
    auto hidden = thumbnailHostCommit({false, true}, nullptr, blank, true);
    auto fallback = thumbnailHostCommit({false, false}, nullptr, blank, true);
    commitOk = commitOk && sprite.installBlank && sprite.permit
        && !notDrawn.installBlank && !notDrawn.permit
        && hidden.installBlank && hidden.permit
        && !fallback.installBlank && !fallback.permit
        && !thumbnailHostCommit({true, false}, blank, blank, true).installBlank
        && !thumbnailHostCommit({true, false}, nullptr, blank, true).installBlank
        && thumbnailHostCommit({false, true}, nullptr, blank, true).installBlank;
  }

  // Hidden signal + 2-poll hysteresis.
  bool hiddenOk = true;
  {
    const RECT fullScreen{0, 0, 1920, 1080};
    const RECT gameClip{161, 67, 1759, 965};
    hiddenOk = hiddenOk
        && thumbnailHiddenSignal(true, true, true, gameClip, fullScreen)
        && thumbnailHiddenSignal(true, false, true, fullScreen, fullScreen) == false
        && thumbnailHiddenSignal(false, false, true, gameClip, fullScreen)
        && thumbnailHiddenSignal(false, false, true, fullScreen, fullScreen) == false
        && thumbnailHiddenSignal(false, false, false, fullScreen, fullScreen) == false;
    ThumbnailHiddenDetector detector;
    hiddenOk = hiddenOk && !detector.observe(true) && detector.observe(true) && detector.stable()
        && detector.observe(true) && detector.observe(false) && detector.stable()
        && !detector.observe(false) && !detector.stable();
    detector.reset();
    hiddenOk = hiddenOk && !detector.stable() && !detector.observe(true) && !detector.stable();
  }

  // ---------------- display latch: all modes, sprite==blank replaced by
  // blank() == sprite||hidden and shape only with sprite.
  bool displayOk = true;
  {
    const ThumbnailCursorFrame frames[] = {{false,false},{true,false},{false,true},{true,true}};
    for (const auto& initial : frames) {
      for (const auto& authority : frames) {
        for (const bool hold : {false, true}) {
          ThumbnailCursorDisplay display;
          display.update(initial, initial.sprite ? gameShape : nullptr, false);
          const auto beforeFrame = display.frame();
          const HCURSOR beforeShape = display.shape();
          if (display.frame().sprite && display.frame().hidden) displayOk = false;
          if (display.frame().blank() != (display.frame().sprite || display.frame().hidden)) displayOk = false;
          if (!display.frame().sprite && display.shape() != nullptr) displayOk = false;
          display.update(authority, authority.sprite ? gameShape : nullptr, hold);
          if (display.frame().sprite && display.frame().hidden) displayOk = false;
          if (display.frame().blank() != (display.frame().sprite || display.frame().hidden)) displayOk = false;
          if (hold) {
            if (display.frame().sprite != beforeFrame.sprite || display.frame().hidden != beforeFrame.hidden ||
                display.shape() != beforeShape || !display.latched()) displayOk = false;
          } else {
            const bool sprite = authority.sprite && gameShape != nullptr;
            const bool hidden = !authority.sprite && authority.hidden;
            if (display.frame().sprite != sprite || display.frame().hidden != hidden ||
                display.shape() != (sprite ? gameShape : nullptr) || display.latched()) displayOk = false;
          }
        }
      }
    }
    ThumbnailCursorDisplay latch;
    latch.update({true,false}, gameShape, false);
    latch.update({false,true}, nullptr, true); // held: stays Sprite
    const bool heldLatch = latch.frame().sprite && !latch.frame().hidden && latch.shape() == gameShape && latch.latched();
    latch.update({true,true}, gameShape, true); // invalid/same held frame stays latched
    const bool heldInvalid = latch.frame().sprite && !latch.frame().hidden;
    latch.update({false,true}, nullptr, false); // release applies latest authority
    const bool released = !latch.frame().sprite && latch.frame().hidden && latch.frame().blank()
        && latch.shape() == nullptr && !latch.latched();
    latch.update({true,false}, gameShape, false);
    latch.downgrade();
    const bool downgraded = latch.frame().visibleFallback() && !latch.frame().blank() && latch.shape() == nullptr;
    displayOk = displayOk && heldLatch && heldInvalid && released && downgraded;
    if (!displayOk) std::cerr << "display detail: heldLatch=" << heldLatch << " heldInvalid=" << heldInvalid
        << " released=" << released << " downgraded=" << downgraded << std::endl;
  }

  // Host cursor refresh logic (pure): toggle when cached equals desired but the
  // global cursor is stale.
  bool refreshOk = true;
  {
    const auto different = thumbnailHostCursorRefresh(waitCursor, arrow, true, true, waitCursor);
    const auto matched = thumbnailHostCursorRefresh(blank, blank, true, true, blank);
    const auto stale = thumbnailHostCursorRefresh(blank, blank, true, true, waitCursor);
    const auto hiddenGlobal = thumbnailHostCursorRefresh(blank, blank, true, false, nullptr);
    refreshOk = different.set && !different.toggle
        && !matched.set && !matched.toggle
        && stale.set && stale.toggle
        && hiddenGlobal.set && hiddenGlobal.toggle
        && !thumbnailHostCursorRefresh(waitCursor, nullptr, true, true, nullptr).set;
  }

  // ------------------------------------------------ real global cursor tests
  bool realCursorOk = true;
  bool snapshotOk = true;
  bool askerRehideOk = true;
  {
    HWND owner{};
    if (!createCursorProbeOwner(owner)) {
      realCursorOk = snapshotOk = askerRehideOk = false;
    } else {
      CURSORINFO info{sizeof(info)};
      // Starting from the unset busy ring, the explicit arrow is installed.
      SetCursor(waitCursor);
      const bool waitShowing = cursorProbeWaitGlobal(waitCursor);
      thumbnailApplyHostCursor(arrow, blank, blankAlt, arrow);
      const bool arrowFromWait = cursorProbeWaitGlobal(arrow);
      // Blank installs in Sprite/Hidden modes; release restores only our blank.
      thumbnailApplyHostCursor(blank, blank, blankAlt, arrow);
      const bool blankShowing = cursorProbeWaitGlobal(blank);
      const auto releaseNoSnapshot = thumbnailReleaseHostCursor(blank, blankAlt, arrow, arrow, nullptr, nullptr);
      const bool releasedOurs = releaseNoSnapshot.released && releaseNoSnapshot.restored == arrow;
      const bool arrowAfterRelease = cursorProbeWaitGlobal(arrow);
      // A game-set shape is never overwritten.
      SetCursor(cross);
      const bool crossShowing = cursorProbeWaitGlobal(cross);
      const bool notOurs = !thumbnailReleaseHostCursor(blank, blankAlt, arrow, arrow, nullptr, nullptr).released;
      GetCursorInfo(&info);
      const bool gameShapePreserved = crossShowing && info.flags == CURSOR_SHOWING && info.hCursor == cross;
      // Hidden global is not treated as our blank; release does nothing and
      // never calls SetCursor(nullptr).
      SetCursor(nullptr);
      const bool hiddenStays = cursorProbeWaitHidden();
      const bool hiddenNotOurs = hiddenStays &&
          !thumbnailReleaseHostCursor(blank, blankAlt, arrow, arrow, nullptr, nullptr).released;
      const bool hiddenAfterRelease = hiddenNotOurs;
      realCursorOk = waitShowing && arrowFromWait && blankShowing && releasedOurs &&
          arrowAfterRelease && notOurs && gameShapePreserved && hiddenStays &&
          hiddenNotOurs && hiddenAfterRelease;
      if (!realCursorOk)
        std::cerr << "cursor probe detail: real wait=" << waitShowing << " arrowFromWait=" << arrowFromWait
            << " blank=" << blankShowing << " released=" << releasedOurs
            << " arrowAfter=" << arrowAfterRelease << " notOurs=" << notOurs
            << " gamePreserved=" << gameShapePreserved << " hiddenStays=" << hiddenStays
            << " hiddenNotOurs=" << hiddenNotOurs << " hiddenAfter=" << hiddenAfterRelease << std::endl;

      // Arm snapshot: visible/copyable shape vs hidden fallback explicit arrow.
      SetCursor(cross);
      cursorProbeWaitGlobal(cross);
      ThumbnailArmSnapshot visibleSnap = thumbnailCaptureArmSnapshot(blank, arrow);
      ICONINFO snapIcon{};
      const bool snapVisible = visibleSnap.owned && visibleSnap.shape && visibleSnap.shape != arrow &&
          visibleSnap.source == cross && GetIconInfo(visibleSnap.shape, &snapIcon) &&
          (snapIcon.hbmMask || snapIcon.hbmColor);
      if (snapIcon.hbmColor) DeleteObject(snapIcon.hbmColor);
      if (snapIcon.hbmMask) DeleteObject(snapIcon.hbmMask);
      thumbnailDestroyArmSnapshot(visibleSnap);
      SetCursor(nullptr);
      cursorProbeWaitHidden();
      ThumbnailArmSnapshot hiddenSnap = thumbnailCaptureArmSnapshot(blank, arrow);
      const bool snapHidden = !hiddenSnap.owned && hiddenSnap.shape == arrow && hiddenSnap.source == arrow;
      thumbnailDestroyArmSnapshot(hiddenSnap);
      snapshotOk = snapVisible && snapHidden;

      // D6 release: captured source preferred, owned snapshot safe ordering,
      // explicit arrow fallback, unrelated game-set shape preserved.
      bool releaseOk = true;
      {
        const HCURSOR hand = LoadCursorW(nullptr, MAKEINTRESOURCEW(32649));
        if (!hand) releaseOk = false;
        else {
          SetCursor(hand);
          cursorProbeWaitGlobal(hand);
          ThumbnailArmSnapshot snap = thumbnailCaptureArmSnapshot(blank, arrow);
          const HCURSOR ownedShape = snap.shape;
          const bool capturedHand = snap.owned && snap.source == hand && snap.shape && snap.shape != arrow;
          thumbnailApplyHostCursor(ownedShape, blank, blankAlt, arrow);
          const bool fallbackShown = cursorProbeWaitGlobal(ownedShape);
          // Unrelated game-set shape survives a release attempt.
          SetCursor(cross);
          cursorProbeWaitGlobal(cross);
          const auto preserved = thumbnailReleaseHostCursor(blank, blankAlt, hand, arrow, snap.shape, snap.source);
          CURSORINFO preserveInfo{sizeof(preserveInfo)};
          GetCursorInfo(&preserveInfo);
          const bool gamePreserved = !preserved.released && preserveInfo.flags == CURSOR_SHOWING &&
              preserveInfo.hCursor == cross;
          // VisibleFallback snapshot copy installed; release restores the
          // captured hand source before the snapshot handle is freed.
          thumbnailApplyHostCursor(ownedShape, blank, blankAlt, arrow);
          cursorProbeWaitGlobal(ownedShape);
          const auto restored = thumbnailReleaseArmSnapshot(snap, blank, blankAlt, arrow);
          const bool handRestored = restored.released && restored.restored == hand &&
              cursorProbeWaitGlobal(hand);
          // No snapshot -> explicit IDC_ARROW.
          thumbnailApplyHostCursor(blank, blank, blankAlt, arrow);
          cursorProbeWaitGlobal(blank);
          ThumbnailArmSnapshot empty;
          const auto fallback = thumbnailReleaseArmSnapshot(empty, blank, blankAlt, arrow);
          const bool arrowFallback = fallback.released && fallback.restored == arrow &&
              cursorProbeWaitGlobal(arrow);
          releaseOk = releaseOk && capturedHand && fallbackShown && gamePreserved &&
              handRestored && arrowFallback;
        }
        // Source invalid: the owned snapshot copy is selected, so release must
        // not destroy the handle under the cursor.
        HCURSOR customSource = hand ? reinterpret_cast<HCURSOR>(CopyIcon(hand)) : nullptr;
        if (!customSource) releaseOk = false;
        else {
          SetCursor(customSource);
          cursorProbeWaitGlobal(customSource);
          ThumbnailArmSnapshot snap = thumbnailCaptureArmSnapshot(blank, arrow);
          const HCURSOR ownedShape = snap.shape;
          const bool capturedCustom = snap.owned && snap.source == customSource && ownedShape;
          thumbnailApplyHostCursor(ownedShape, blank, blankAlt, arrow);
          cursorProbeWaitGlobal(ownedShape);
          DestroyCursor(customSource); // invalid source at release
          const auto selected = thumbnailReleaseArmSnapshot(snap, blank, blankAlt, arrow);
          const bool stillValid = thumbnailCursorHandleValid(ownedShape);
          CURSORINFO selectedInfo{sizeof(selectedInfo)};
          GetCursorInfo(&selectedInfo);
          const bool selectedShown = selected.released && selected.restored == ownedShape &&
              selectedInfo.flags == CURSOR_SHOWING && selectedInfo.hCursor == ownedShape && stillValid;
          SetCursor(arrow);
          cursorProbeWaitGlobal(arrow);
          DestroyCursor(ownedShape);
          releaseOk = releaseOk && capturedCustom && selectedShown;
        }
      }
      if (!releaseOk) {
        realCursorOk = false;
        std::cerr << "real detail: releaseOk=0" << std::endl;
      }

      // Asker predicate + direct re-install + rate + atomic target.
      const ThumbnailCursorSample spinnerSample{ThumbnailShapeKind::Shape, gameShape};
      const ThumbnailCursorSample hiddenS{ThumbnailShapeKind::Hidden, nullptr};
      const ThumbnailCursorSample uninformativeS{ThumbnailShapeKind::Uninformative, nullptr};
      const auto should = [&](ThumbnailCursorAnswer ans, ThumbnailCursorSample smp, bool permit, bool want) {
        return ThumbnailCursorAsker::shouldRehide(ans, smp, blank, permit) == want;
      };
      const bool predicateOk = should({true,true}, spinnerSample, true, true)
          && should({true,true}, spinnerSample, false, false)
          && should({true,false}, spinnerSample, true, false)
          && should({false,false}, spinnerSample, true, false)
          && should({true,true}, hiddenS, true, false)
          && should({true,true}, uninformativeS, true, false);
      SetCursor(arrow);
      cursorProbeWaitGlobal(arrow);
      const HCURSOR cachedBefore = GetCursor();
      const bool rehid = ThumbnailCursorAsker::rehideAfterAsk({true,true}, spinnerSample, blank, true);
      const bool rehidGlobal = cursorProbeWaitGlobal(blank);
      const bool noFalse = !ThumbnailCursorAsker::rehideAfterAsk({true,false}, spinnerSample, blank, true);
      const bool noHidden = !ThumbnailCursorAsker::rehideAfterAsk({true,true}, hiddenS, blank, true);
      const bool noPermit = !ThumbnailCursorAsker::rehideAfterAsk({true,true}, spinnerSample, blank, false);
      thumbnailApplyHostCursor(arrow, blank, blankAlt, arrow);
      cursorProbeWaitGlobal(arrow);
      askerRehideOk = predicateOk && rehid && rehidGlobal && noFalse && noHidden && noPermit &&
          cachedBefore != nullptr;
      if (!askerRehideOk)
        std::cerr << "asker detail: predicate=" << predicateOk << " rehid=" << rehid
            << " rehidGlobal=" << rehidGlobal << " noFalse=" << noFalse << " noHidden=" << noHidden
            << " noPermit=" << noPermit << " cachedBefore=" << cachedBefore << " get=" << GetCursor() << std::endl;
      // Askers ignore the alternate host blank as a sample shape too.
      bool blankAltSampleOk = false;
      {
        thumbnailApplyHostCursor(blankAlt, blank, blankAlt, arrow);
        const bool altShown = cursorProbeWaitGlobal(blankAlt);
        CursorProbeGame askGame;
        if (altShown && askGame.start()) {
          askGame.wantsPointer = true; askGame.hide = false; askGame.shape = gameShape; askGame.stalled = false;
          ThumbnailCursorAsker altAsker;
          if (altAsker.start(blank, blankAlt)) {
            altAsker.setPermit(true);
            altAsker.setTarget(askGame.hwnd.load(), MAKELPARAM(HTCLIENT, WM_MOUSEMOVE));
            altAsker.requestAsk();
            const auto deadline = std::chrono::steady_clock::now() + std::chrono::seconds(2);
            ThumbnailCursorAsker::Observation obs{};
            while (std::chrono::steady_clock::now() < deadline) {
              obs = altAsker.latestObservation();
              if (obs.revision && obs.answer.answered && obs.answer.wantsPointer) break;
              Sleep(2);
            }
            blankAltSampleOk = obs.revision && obs.answer.answered && obs.answer.wantsPointer &&
                obs.sample.kind == ThumbnailShapeKind::Uninformative && !obs.rehidden &&
                altAsker.reinstalls() == 0;
            altAsker.stop();
          }
        }
        thumbnailApplyHostCursor(arrow, blank, blankAlt, arrow);
        cursorProbeWaitGlobal(arrow);
      }
      askerRehideOk = askerRehideOk && blankAltSampleOk;
      if (!blankAltSampleOk)
        std::cerr << "asker detail: blankAltSample=0" << std::endl;

      // Stale refresh: our thread cached blank, a foreign topmost window owned
      // the pointer and displayed cross, then went away. The owner thread
      // re-asserts blank through the toggle refresh path (SetCursor same would
      // early-return).
      thumbnailApplyHostCursor(blank, blank, blankAlt, arrow);
      cursorProbeWaitGlobal(blank);
      POINT cp{};
      GetCursorPos(&cp);
      CursorProbeForeign foreign;
      bool staleRefreshOk = false;
      if (foreign.start(cp)) {
        const bool foreignCross = cursorProbeWaitGlobal(cross);
        CURSORINFO foreignInfo{sizeof(foreignInfo)};
        GetCursorInfo(&foreignInfo);
        const bool foreignShown = WindowFromPoint(cp) == foreign.hwnd.load();
        foreign.stop();
        cursorProbePump(30);
        thumbnailApplyHostCursor(blank, blank, blankAlt, arrow);
        const bool refreshed = cursorProbeWaitGlobal(blank);
        staleRefreshOk = foreignCross && foreignShown && refreshed;
        if (!staleRefreshOk)
          std::cerr << "real detail: stale foreignCross=" << foreignCross << " shown=" << foreignShown
              << " refreshed=" << refreshed << std::endl;
      }
      if (!staleRefreshOk) realCursorOk = false;
      DestroyWindow(owner);
    }
  }

  // Ask rate + poll bound (no per-WM_SETCURSOR ask; coalesced >=100 ms apart).
  bool rateOk = true;
  bool atomicTargetOk = true;
  {
    CursorProbeGame rateGame;
    if (!rateGame.start()) {
      rateOk = false;
    } else {
      rateGame.wantsPointer = true; rateGame.hide = false; rateGame.shape = gameShape; rateGame.stalled = false;
      ThumbnailCursorAsker rateAsker;
      if (!rateAsker.start(blank)) rateOk = false;
      if (rateOk) {
        rateAsker.setTarget(rateGame.hwnd.load(), MAKELPARAM(HTCLIENT, WM_MOUSEMOVE));
        rateAsker.requestAsk();
        const auto warm = std::chrono::steady_clock::now() + std::chrono::milliseconds(600);
        while (std::chrono::steady_clock::now() < warm && rateGame.asked.load() == 0) Sleep(2);
        const unsigned long long baseAsks = rateAsker.asks();
        const auto begin = std::chrono::steady_clock::now();
        while (std::chrono::steady_clock::now() - begin < std::chrono::milliseconds(1100)) {
          rateAsker.requestAsk();
          Sleep(1);
        }
        const unsigned long long burst = rateAsker.asks() - baseAsks;
        rateOk = rateOk && burst >= 1 && burst <= 12;
        const unsigned long long pollBase = rateAsker.asks();
        Sleep(650);
        const unsigned long long pollDelta = rateAsker.asks() - pollBase;
        rateOk = rateOk && pollDelta >= 2 && pollDelta <= 5;
        rateAsker.stop();
      }
    }
    ThumbnailCursorAsker snapshotAsker;
    const HWND h1 = reinterpret_cast<HWND>(static_cast<uintptr_t>(0x1001));
    const HWND h2 = reinterpret_cast<HWND>(static_cast<uintptr_t>(0x1002));
    const LPARAM d1 = MAKELPARAM(1, 2), d2 = MAKELPARAM(3, 4);
    snapshotAsker.setTarget(h1, d1);
    std::atomic<bool> done{false};
    std::thread writer([&] {
      for (int i = 0; i < 300000; ++i) snapshotAsker.setTarget((i & 1) ? h1 : h2, (i & 1) ? d1 : d2);
      done = true;
    });
    while (!done.load()) {
      const auto target = snapshotAsker.target();
      if (!((target.window == h1 && target.detail == d1) || (target.window == h2 && target.detail == d2))) {
        atomicTargetOk = false;
        break;
      }
    }
    writer.join();
    const auto target = snapshotAsker.target();
    if (!((target.window == h1 && target.detail == d1) || (target.window == h2 && target.detail == d2)))
      atomicTargetOk = false;
  }

  // Forwarding gate reads the block's routing state, never a cursor frame.
  const bool routes = !thumbnailInputClickThrough(ThumbnailInputState::Active);
  const bool forwardGate = thumbnailForwardsInput(routes, WM_MOUSEMOVE)
      && !thumbnailForwardsInput(false, WM_MOUSEMOVE)
      && !thumbnailForwardsInput(true, WM_SETCURSOR) && !thumbnailForwardsInput(true, WM_KEYDOWN);
  const bool statesEnumerated = thumbnailInputState({true, true, true, true, true}) == ThumbnailInputState::Active
      && thumbnailInputState({true, true, false, true, true}) == ThumbnailInputState::NoTarget
      && thumbnailInputState({true, true, true, false, true}) == ThumbnailInputState::NotForeground
      && thumbnailInputState({true, true, true, true, false}) == ThumbnailInputState::CaptureLost
      && thumbnailInputState({true, false, true, true, true}) == ThumbnailInputState::Stopped
      && thumbnailInputState({false, true, true, true, true}) == ThumbnailInputState::Stopped
      && !thumbnailInputClickThrough(ThumbnailInputState::Active)
      && thumbnailInputClickThrough(ThumbnailInputState::NoTarget)
      && thumbnailInputClickThrough(ThumbnailInputState::Stopped)
      && thumbnailInputClickThrough(ThumbnailInputState::CaptureLost)
      && thumbnailInputClickThrough(ThumbnailInputState::NotForeground);

  // Real host window style driven through every state (unchanged).
  const auto map = probeThumbnailMap();
  RECT region = map.hitRegion();
  const POINT overlayPoint{960, 540};
  const bool insideRegion = PtInRect(&region, overlayPoint) != FALSE;
  bool hostStyle = false;
  WNDCLASSEXW probeHostClass = ThumbnailAsrRuntime::hostClass();
  if (RegisterClassExW(&probeHostClass) || GetLastError() == ERROR_CLASS_ALREADY_EXISTS) {
    const HWND probeHost = CreateWindowExW(ThumbnailAsrRuntime::hostBaseExStyle(), probeHostClass.lpszClassName,
        L"", WS_POPUP, 0, 0, 1, 1, nullptr, nullptr, probeHostClass.hInstance, nullptr);
    if (probeHost) {
      const auto stateHit = [&](ThumbnailInputState state, bool& clickThrough) {
        if (!ThumbnailAsrRuntime::applyInputState(probeHost, state)) return ThumbnailHitTest{false, false};
        const LONG_PTR style = GetWindowLongPtrW(probeHost, GWL_EXSTYLE);
        clickThrough = (style & WS_EX_TRANSPARENT) != 0;
        return thumbnailHitTest(clickThrough, insideRegion);
      };
      const bool baseClear = (ThumbnailAsrRuntime::hostBaseExStyle() & WS_EX_TRANSPARENT) == 0;
      const bool createdClear = baseClear && (GetWindowLongPtrW(probeHost, GWL_EXSTYLE) & WS_EX_TRANSPARENT) == 0;
      bool activeClickThrough{};
      const ThumbnailHitTest active = stateHit(ThumbnailInputState::Active, activeClickThrough);
      bool inactiveSetsBit = true;
      for (const ThumbnailInputState state : {ThumbnailInputState::NoTarget, ThumbnailInputState::Stopped,
              ThumbnailInputState::CaptureLost, ThumbnailInputState::NotForeground}) {
        bool clickThrough{};
        const ThumbnailHitTest hit = stateHit(state, clickThrough);
        if (!clickThrough || hit.host || !hit.below) inactiveSetsBit = false;
      }
      bool recoveredClickThrough{};
      const ThumbnailHitTest activeAgain = stateHit(ThumbnailInputState::Active, recoveredClickThrough);
      hostStyle = createdClear && insideRegion && !activeClickThrough
          && active.host && !active.below && inactiveSetsBit && !recoveredClickThrough
          && activeAgain.host && !activeAgain.below;
      DestroyWindow(probeHost);
    }
  }

  const bool askerPlanOk = [&] {
    const auto initial = ThumbnailCursorAsker::planAsk(110, 0, false);
    const auto pollWait = ThumbnailCursorAsker::planAsk(0, 200, false);
    const auto cooldownRequest = ThumbnailCursorAsker::planAsk(50, 150, true);
    const auto dueOnly = ThumbnailCursorAsker::planAsk(120, 80, false);
    const auto requestAfterDue = ThumbnailCursorAsker::planAsk(110, 50, true);
    const auto cooldownDue = ThumbnailCursorAsker::planAsk(109, -5, false);
    const auto initialRequest = ThumbnailCursorAsker::planAsk(110, 200, true);
    const auto zeroDue = ThumbnailCursorAsker::planAsk(0, 0, false);
    return initial.ask && initial.waitMs == 0
        && !pollWait.ask && pollWait.waitMs == 200
        && !cooldownRequest.ask && cooldownRequest.waitMs == 60
        && !dueOnly.ask && dueOnly.waitMs == 80
        && requestAfterDue.ask && requestAfterDue.waitMs == 0
        && !cooldownDue.ask && cooldownDue.waitMs == 1
        && initialRequest.ask
        && !zeroDue.ask && zeroDue.waitMs == 110;
  }();
  const bool cursorCacheOk = [&] {
    ThumbnailCursorAskCache cached{};
    cached.pointer = {100, 200};
    cached.pointerKnown = true;
    cached.gestureRecipient = reinterpret_cast<HWND>(static_cast<uintptr_t>(0x11));
    cached.foreground = reinterpret_cast<HWND>(static_cast<uintptr_t>(0x22));
    cached.source = reinterpret_cast<HWND>(static_cast<uintptr_t>(0x22));
    const auto due = [&](auto mutate, long long elapsed) {
      ThumbnailCursorAskCache current = cached;
      mutate(current);
      return thumbnailCursorAskTargetDue(current, cached, true, elapsed);
    };
    return thumbnailCursorAskTargetDue(cached, cached, false, 0)
        && !thumbnailCursorAskTargetDue(cached, cached, true, 0)
        && !thumbnailCursorAskTargetDue(cached, cached, true, 49)
        && thumbnailCursorAskTargetDue(cached, cached, true, 50)
        && thumbnailCursorAskTargetDue(cached, cached, true, -1)
        && due([](ThumbnailCursorAskCache& c) { c.pointer.x = 101; }, 10)
        && due([](ThumbnailCursorAskCache& c) { c.pointerKnown = false; }, 10)
        && due([](ThumbnailCursorAskCache& c) { c.hiddenStable = true; }, 10)
        && due([](ThumbnailCursorAskCache& c) {
             c.gestureRecipient = reinterpret_cast<HWND>(static_cast<uintptr_t>(0x12));
           }, 10)
        && due([](ThumbnailCursorAskCache& c) {
             c.foreground = reinterpret_cast<HWND>(static_cast<uintptr_t>(0x23));
           }, 10)
        && due([](ThumbnailCursorAskCache& c) {
             c.source = reinterpret_cast<HWND>(static_cast<uintptr_t>(0x24));
           }, 10)
        && due([](ThumbnailCursorAskCache& c) { c.warped = true; }, 10);
  }();
  const bool outputRecheckOk = kThumbnailOutputCheckMs == 1000
      && thumbnailOutputRecheckMessage(WM_DISPLAYCHANGE)
      && thumbnailOutputRecheckMessage(WM_DPICHANGED)
      && thumbnailOutputRecheckMessage(WM_SETTINGCHANGE)
      && !thumbnailOutputRecheckMessage(WM_MOUSEMOVE)
      && !thumbnailOutputRecheckMessage(WM_WINDOWPOSCHANGED)
      && thumbnailCachedFactoryNeedsRecreate(true, false)
      && thumbnailCachedFactoryNeedsRecreate(false, true)
      && thumbnailCachedFactoryNeedsRecreate(false, false)
      && !thumbnailCachedFactoryNeedsRecreate(true, true);
  const bool trancheOk = askerPlanOk && cursorCacheOk && outputRecheckOk;
  const bool valid = blankShape && shapeOnly && sampleFilterOk && authorityOk && commitOk &&
      hiddenOk && displayOk && refreshOk && realCursorOk && snapshotOk && askerRehideOk &&
      rateOk && atomicTargetOk && forwardGate && statesEnumerated && hostStyle && trancheOk;
  if (gameShape) DestroyCursor(gameShape);
  if (!valid) {
    std::cerr << "cursor probe detail: base=" << (blankShape && shapeOnly) << " filter=" << sampleFilterOk
        << " auth=" << authorityOk << " commit=" << commitOk << " hidden=" << hiddenOk
        << " display=" << displayOk << " refresh=" << refreshOk << " real=" << realCursorOk
        << " snapshot=" << snapshotOk << " asker=" << askerRehideOk << " rate=" << rateOk
        << " atomic=" << atomicTargetOk << " forward=" << forwardGate << " states=" << statesEnumerated
        << " hostStyle=" << hostStyle << " tranche=" << trancheOk
        << " askerPlan=" << askerPlanOk << " cursorCache=" << cursorCacheOk
        << " outputRecheck=" << outputRecheckOk << std::endl;
    error("cursor intent probe failed");
    return false;
  }
  std::cout << "cursor-intent-probe PASS"
      << " modes=sprite+hidden+visible-fallback"
      << " false+system->sprite+blank=1"
      << " true+hidden->hidden+blank-no-sprite=1"
      << " false+hidden-signal->hidden=1"
      << " hidden-signal=capture-or-clip+2-poll-hysteresis"
      << " timeout-keeps=1 hidden-never-from-timeout=1"
      << " arm-snapshot=visible-copy-or-explicit-arrow"
      << " host-cursor-samples-ignored=1"
      << " no-busy-ring=1 explicit-arrow=1"
      << " blank-installed-iff-sprite-drawn-or-hidden=1"
      << " draw-before-blank=commit-drawn-gate draw-failure-visible-fallback=1"
      << " single-frame-latch=1"
      << " release=captured-source+owned-snapshot-safe+arrow-fallback+game-shape-preserved"
      << " release-order=restore-before-free"
      << " refresh-toggle=1"
      << " asker-rehide=owner-direct+permit-only worker-cross-thread-inactive blankalt-ignored=1 rate-bounded poll=200ms"
      << " asker-plan=notified-min110-poll200 wait>=1ms"
      << " cursor-cache=pointer-state-50ms-fallback"
      << " output-check=1000ms+display-dpi-settings+factory-iscurrent"
      << " atomic-target-snapshot=1"
      << " mask-only+forced-failure=1"
      << " stop-restore=asr-client-no-post+scale-visual-post"
      << " rounding=pixel-centre+lround-hotspot+negative-precise"
      << " edges=initial-band-clamp+repeated-edge-stable+sprite-tip+arm-no-visual-restore"
      << " active=not-click-through states=4" << std::endl;
  return true;
}

// Combined ASR+AIS cursor policy probe. Pure policy assertions plus real global
// cursor checks against a temporary owner window; no game, overlay, capture or
// hardware is involved.
bool combinedCursorPolicyProbe() {
  const auto arrow = LoadCursorW(nullptr, MAKEINTRESOURCEW(32512));
  const auto cross = LoadCursorW(nullptr, MAKEINTRESOURCEW(32515));
  const auto blank = thumbnailBlankCursor();
  const auto blankAlt = thumbnailBlankCursorAlt();
  if (!arrow || !cross || !blank || !blankAlt || kCombinedHiddenPollMs > 50) return false;
  bool ok = true;
  HCURSOR shapeOut{};
  {
    ThumbnailCursorAuthority auth;
    const auto initial = auth.frame(arrow, false, shapeOut);
    ok = ok && initial.visibleFallback() && !initial.blank() && shapeOut == nullptr;
    auth.observe({false, false}, {ThumbnailShapeKind::Hidden, nullptr});
    const auto afterTimeout = auth.frame(arrow, false, shapeOut);
    ok = ok && afterTimeout.visibleFallback() && !afterTimeout.blank() && shapeOut == nullptr;
  }
  {
    ThumbnailCursorAuthority auth;
    auth.observe({true, false}, {ThumbnailShapeKind::Uninformative, nullptr});
    auto frame = auth.frame(arrow, false, shapeOut);
    ok = ok && frame.sprite && !frame.hidden && frame.blank() && shapeOut == arrow;
    frame = auth.frame(arrow, true, shapeOut);
    ok = ok && !frame.sprite && frame.hidden && frame.blank() && shapeOut == nullptr;
    frame = auth.frame(arrow, false, shapeOut);
    ok = ok && frame.sprite && !frame.hidden && shapeOut == arrow;
    auth.observe({true, true}, {ThumbnailShapeKind::Shape, cross});
    frame = auth.frame(arrow, false, shapeOut);
    ok = ok && frame.sprite && !frame.hidden && shapeOut == cross;
    auth.observe({true, true}, {ThumbnailShapeKind::Hidden, nullptr});
    frame = auth.frame(arrow, false, shapeOut);
    ok = ok && !frame.sprite && frame.hidden && frame.blank() && shapeOut == nullptr;
    auth.observe({true, true}, {ThumbnailShapeKind::Uninformative, nullptr});
    frame = auth.frame(arrow, false, shapeOut);
    ok = ok && !frame.sprite && frame.hidden;
  }
  {
    ThumbnailCursorAuthority auth;
    auth.observe({true, true}, {ThumbnailShapeKind::Shape, cross});
    auto frame = auth.frame(arrow, false, shapeOut);
    ok = ok && frame.sprite && shapeOut == cross;
    auth.observe({false, false}, {ThumbnailShapeKind::Hidden, nullptr});
    frame = auth.frame(arrow, true, shapeOut);
    ok = ok && frame.sprite && !frame.hidden && shapeOut == cross;
  }
  {
    ThumbnailCursorAuthority auth;
    auth.observe({true, true}, {ThumbnailShapeKind::Uninformative, nullptr});
    const auto frame = auth.frame(arrow, false, shapeOut);
    ok = ok && frame.sprite && !frame.hidden && shapeOut == arrow;
  }
  {
    ThumbnailCursorDisplay display;
    display.update({true, false}, cross, false);
    display.update({false, true}, nullptr, true);
    ok = ok && display.frame().sprite && !display.frame().hidden && display.shape() == cross && display.latched();
    display.update({false, true}, nullptr, false);
    ok = ok && !display.frame().sprite && display.frame().hidden && display.frame().blank()
        && display.shape() == nullptr && !display.latched();
  }
  {
    ThumbnailArmSnapshot snapshotArrow{};
    snapshotArrow.shape = arrow; snapshotArrow.source = arrow; snapshotArrow.owned = false;
    ThumbnailArmSnapshot snapshotOwned{};
    snapshotOwned.shape = cross; snapshotOwned.source = cross; snapshotOwned.owned = false;
    const ThumbnailCursorFrame frames[] = {{false, false}, {true, false}, {false, true}, {true, true}};
    for (const auto& frame : frames) {
      for (const bool drawn : {true, false}) {
        const HCURSOR shape = frame.sprite ? cross : nullptr;
        const auto commit = thumbnailHostCommit(frame, shape, blank, drawn);
        const bool expectedBlank = (frame.sprite && !frame.hidden && drawn && shape && shape != blank && blank) ||
            (frame.hidden && !frame.sprite && blank);
        const HCURSOR fallback = combinedFallbackShape(snapshotArrow, arrow);
        const HCURSOR fallbackOwned = combinedFallbackShape(snapshotOwned, arrow);
        const HCURSOR desired = combinedDesiredCursor(frame, commit.permit, blank, fallbackOwned);
        ok = ok && commit.installBlank == expectedBlank && desired != nullptr
            && (commit.installBlank ? desired == blank : desired == fallbackOwned);
        if (!commit.installBlank) ok = ok && combinedDesiredCursor(frame, false, blank, fallback) == fallback;
      }
    }
    ok = ok && combinedFallbackShape(ThumbnailArmSnapshot{}, arrow) == arrow
        && combinedDesiredCursor({}, false, blank, nullptr) != nullptr
        && combinedDesiredCursor({false, true}, true, blank, arrow) == blank
        && combinedDesiredCursor({true, false}, false, blank, arrow) == arrow
        && combinedDesiredCursor({false, false}, false, blank, arrow) == arrow;
    ThumbnailCursorDisplay failed;
    failed.update({true, false}, cross, false);
    failed.downgrade();
    const auto commit = thumbnailHostCommit(failed.frame(), failed.shape(), blank, true);
    const HCURSOR fallback = combinedFallbackShape(snapshotOwned, arrow);
    ok = ok && failed.frame().visibleFallback() && !commit.installBlank
        && combinedDesiredCursor(failed.frame(), false, blank, fallback) == fallback && fallback == cross;
  }
  {
    ThumbnailHiddenDetector detector;
    ok = ok && !detector.observe(true) && !detector.stable()
        && detector.observe(true) && detector.stable()
        && detector.observe(false) && detector.stable()
        && !detector.observe(false) && !detector.stable();
  }
  {
    CursorTransform arm;
    ok = ok && arm.captureCursorWithoutShape() && !arm.active();
  }
  bool realOk = true;
  {
    HWND owner{};
    if (!createCursorProbeOwner(owner)) {
      realOk = false;
    } else {
      // Wake the cursor over the probe owner if the desktop reports it
      // suppressed; the probe never moves the pointer outside the owner.
      POINT prime{};
      if (GetCursorPos(&prime)) {
        SetCursorPos(prime.x + 1, prime.y);
        SetCursorPos(prime.x, prime.y);
      }
      cursorProbePump(30);
      thumbnailApplyHostCursor(arrow, blank, blankAlt, arrow);
      cursorProbeWaitGlobal(arrow);
      const RECT client{240, 66, 1680, 966};
      const auto map = ThumbnailPointerMap::fill(ThumbnailFill::Fit, {0, 0, 1920, 1080}, client);
      CombinedAsrCursor cursor;
      cursor.prepare(reinterpret_cast<HWND>(static_cast<uintptr_t>(1)), 42, client, map);
      const ThumbnailArmSnapshot snap = cursor.snapshotForProbe();
      const bool snapOk = cursor.prepared() && snap.shape != nullptr
          && cursor.fallbackHandle() != nullptr && cursor.blankHandle() != nullptr;
      LRESULT setResult{};
      const bool handled = cursor.handleSetCursor(owner, WM_SETCURSOR, reinterpret_cast<WPARAM>(owner),
          MAKELPARAM(HTCLIENT, WM_MOUSEMOVE), setResult);
      const bool htclientOk = handled && setResult == TRUE && cursor.lastDesiredCursor() != nullptr &&
          cursor.lastDesiredCursor() == cursor.fallbackHandle() &&
          cursorProbeWaitGlobal(cursor.fallbackHandle());
      thumbnailApplyHostCursor(cursor.blankHandle(), blank, blankAlt, arrow);
      const bool blankShown = cursorProbeWaitGlobal(cursor.blankHandle());
      // Non-HTCLIENT WM_SETCURSOR releases our blank/snapshot, restores the
      // captured native shape and defers to DefWindowProcW (never nullptr).
      LRESULT nonClientResult{};
      const bool nonClientHandled = cursor.handleSetCursor(owner, WM_SETCURSOR,
          reinterpret_cast<WPARAM>(owner), MAKELPARAM(HTNOWHERE, 0), nonClientResult);
      const bool nonClientRestored = nonClientHandled && cursor.nonClientSetCursorCalled() &&
          cursor.nonClientSetCursorResult() == nonClientResult &&
          cursor.lastRelease().released && cursorProbeWaitGlobal(arrow);
      CURSORINFO nonClientInfo{sizeof(nonClientInfo)};
      const bool nonClientNotNull = GetCursorInfo(&nonClientInfo) &&
          nonClientInfo.flags == CURSOR_SHOWING && nonClientInfo.hCursor != nullptr;
      thumbnailApplyHostCursor(cursor.blankHandle(), blank, blankAlt, arrow);
      const bool blankShownAgain = cursorProbeWaitGlobal(cursor.blankHandle());
      const bool wasPrepared = cursor.prepared();
      cursor.release();
      const bool releasedToArrow = !cursor.prepared() && cursorProbeWaitGlobal(arrow);
      CURSORINFO after{sizeof(after)};
      const bool showingNotNull = GetCursorInfo(&after) && after.flags == CURSOR_SHOWING && after.hCursor != nullptr;
      SetCursor(nullptr);
      cursorProbeWaitHidden();
      ThumbnailArmSnapshot hiddenSnap = thumbnailCaptureArmSnapshot(blank, arrow);
      const bool hiddenFallback = !hiddenSnap.owned && hiddenSnap.shape == arrow && hiddenSnap.source == arrow;
      thumbnailDestroyArmSnapshot(hiddenSnap);
      thumbnailApplyHostCursor(arrow, blank, blankAlt, arrow);
      cursorProbeWaitGlobal(arrow);
      realOk = snapOk && htclientOk && blankShown && nonClientHandled && nonClientRestored &&
          nonClientNotNull && blankShownAgain && wasPrepared && releasedToArrow && showingNotNull &&
          hiddenFallback;
      if (!realOk)
        std::cerr << "real cursor detail: snap=" << snapOk << " htclient=" << htclientOk
            << " blank=" << blankShown << " nonClientHandled=" << nonClientHandled
            << " nonClientRestored=" << nonClientRestored << " nonClientNotNull=" << nonClientNotNull
            << " blankAgain=" << blankShownAgain << " wasPrepared=" << wasPrepared
            << " released=" << releasedToArrow << " showing=" << showingNotNull
            << " hiddenFallback=" << hiddenFallback << std::endl;

      // Tick-path coverage: drive CombinedAsrCursor::tick()/tickForProbe wiring
      // with a controlled asker game (initial synthetic baseline ignored, real
      // ask timeout retains VisibleFallback, FALSE menu resolves Sprite(snapshot)
      // with blank, draw failure falls back and keeps routing, release restores).
      bool tickOk = false;
      CursorProbeGame tickGame;
      if (tickGame.start()) {
        tickGame.wantsPointer = false;
        tickGame.hide = false;
        tickGame.shape = cross;
        tickGame.stalled = true;
        thumbnailApplyHostCursor(arrow, blank, blankAlt, arrow);
        cursorProbeWaitGlobal(arrow);
        CombinedAsrCursor tickCursor;
        tickCursor.prepare(tickGame.hwnd.load(), GetCurrentProcessId(), client, map);
        CombinedAsrCursor::TickProbe probe;
        probe.askTarget = tickGame.hwnd.load();
        const auto first = tickCursor.tickForProbe(owner, probe);
        const bool initialOk = first == CombinedAsrCursor::TickResult::Active &&
            tickCursor.displayFrame().visibleFallback() && !tickCursor.displayFrame().sprite &&
            !tickCursor.blankPermitted() && probe.transformActive && probe.armCalls == 1 &&
            probe.captureWithoutShapeCalls == 1 && probe.captureWithShapeCalls == 0 && probe.drawCalls == 1;
        const HCURSOR tickFallback = tickCursor.fallbackHandle();
        const bool fallbackShown = tickFallback != nullptr &&
            tickCursor.lastDesiredCursor() == tickFallback;
        // Keep ticking while the real ask times out: authority must stay
        // VisibleFallback and routing must stay armed.
        const auto timeoutDeadline = std::chrono::steady_clock::now() + std::chrono::milliseconds(1200);
        while (std::chrono::steady_clock::now() < timeoutDeadline) {
          cursorProbePump(10);
          tickCursor.tickForProbe(owner, probe);
        }
        const bool timeoutOk = tickGame.asked.load() > 0 &&
            tickCursor.displayFrame().visibleFallback() && !tickCursor.displayFrame().sprite &&
            !tickCursor.blankPermitted() && probe.transformActive && probe.armCalls == 1 &&
            tickFallback != nullptr && tickCursor.lastDesiredCursor() == tickFallback;
        // Real FALSE menu answer resolves Sprite(snapshot) and installs blank.
        tickGame.stalled = false;
        tickGame.wantsPointer = false;
        const auto menuDeadline = std::chrono::steady_clock::now() + std::chrono::milliseconds(2500);
        bool spriteSeen = false;
        while (std::chrono::steady_clock::now() < menuDeadline) {
          cursorProbePump(10);
          tickCursor.tickForProbe(owner, probe);
          if (tickCursor.displayFrame().sprite) { spriteSeen = true; break; }
        }
        const bool spriteOk = spriteSeen && tickCursor.displayFrame().sprite &&
            tickCursor.blankPermitted() && tickCursor.snapshotForProbe().shape != nullptr &&
            tickCursor.lastDesiredCursor() == tickCursor.blankHandle();
        // Draw failure: visible fallback, blank released, routing kept.
        const unsigned armBeforeFailure = probe.armCalls;
        probe.drawOk = false;
        const auto failed = tickCursor.tickForProbe(owner, probe);
        const bool drawFailureOk = failed == CombinedAsrCursor::TickResult::Active &&
            tickCursor.displayFrame().visibleFallback() && !tickCursor.blankPermitted() &&
            probe.transformActive && probe.armCalls == armBeforeFailure &&
            tickFallback != nullptr && tickCursor.lastDesiredCursor() == tickFallback;
        probe.drawOk = true;
        tickCursor.release();
        const bool tickReleaseOk = !tickCursor.prepared() && tickCursor.lastRelease().released;
        const bool tickNotNull = tickCursor.lastDesiredCursor() != nullptr ||
            tickCursor.blankHandle() != nullptr;
        tickOk = initialOk && fallbackShown && timeoutOk && spriteOk && drawFailureOk &&
            tickReleaseOk && tickNotNull;
        if (!tickOk)
          std::cerr << "tick detail: initial=" << initialOk << " fallback=" << fallbackShown
              << " timeout=" << timeoutOk << " sprite=" << spriteOk << " drawFail=" << drawFailureOk
              << " release=" << tickReleaseOk << " notNull=" << tickNotNull
              << " asked=" << tickGame.asked.load() << " spriteSeen=" << spriteSeen
              << " frameSprite=" << tickCursor.displayFrame().sprite
              << " frameFallback=" << tickCursor.displayFrame().visibleFallback()
              << " blankPerm=" << tickCursor.blankPermitted()
              << " armCalls=" << probe.armCalls << " active=" << probe.transformActive << std::endl;
        tickGame.stop();
      }
      realOk = realOk && tickOk;
      DestroyWindow(owner);
    }
  }
  ok = ok && realOk;
  if (!ok) {
    std::cerr << "combined cursor policy probe detail: real=" << realOk << std::endl;
    error("combined cursor policy probe failed");
    return false;
  }
  std::cout << "combined-cursor-probe PASS"
      << " route=SCALE+ASR+AIS"
      << " tick-path=initial-visible-fallback+timeout-retains+arm-without-shape+draw-failure-fallback-keeps-routing+release-restores"
      << " handleSetCursor=htclient-fallback+non-htclient-release-restore"
      << " false+no-hidden->sprite(snapshot/arrow)=1 false+hidden->hidden=1"
      << " true+shape->sprite=1 true+hidden->hidden=1"
      << " held-latch=1 blank-iff-sprite-drawn-or-hidden=1"
      << " visible-fallback=snapshot-or-arrow=1"
      << " never-setcursor-nullptr=1"
      << " arm-snapshot=visible-copy-or-explicit-arrow=1"
      << " hidden-poll-cadence=50ms+2-sample-hysteresis=1"
      << " release=blank+restore-arrow(stop+alt-tab+foreground-loss+hide)=1"
      << std::endl;
  return true;
}

// Combined ASR+AIS hit-region and pointer-mapping probe: stretch/fit host
// union (overlay-local), edge clicks inside the game client, bar/cropped
// rejection, off-center fit warped pointer retained, escaped warped pointer
// rejected, and WGC cover keeping fit geometry.
bool combinedHitRegionProbe() {
  const RECT output{0, 0, 1920, 1080};
  const auto mapPoint = [](const ThumbnailPointerMap& map, const RECT& client, POINT screen, bool warped,
      POINT warpedClient, bool clampPoint, POINT& out) {
    return combinedMapOverlayPoint(map.image, map.visible, client,
        static_cast<UINT>(client.right - client.left), static_cast<UINT>(client.bottom - client.top),
        96, 96, screen, warped, warpedClient, clampPoint, out);
  };
  bool ok = true;
  POINT c{};
  const RECT stretchClient{160, 66, 1760, 966};
  const auto stretch = ThumbnailPointerMap::fill(ThumbnailFill::Stretch, output, stretchClient);
  const RECT stretchRegion = stretch.asrHostRegion(stretchClient);
  const RECT stretchLocal = outputLocalRect(stretchRegion, output);
  ok = ok && EqualRect(&stretch.image, &output) && EqualRect(&stretch.visible, &output)
      && EqualRect(&stretchRegion, &output) && EqualRect(&stretchLocal, &output)
      && mapPoint(stretch, stretchClient, {0, 0}, false, {}, false, c) && c.x == 0 && c.y == 0
      && mapPoint(stretch, stretchClient, {1919, 1079}, false, {}, false, c) && c.x == 1599 && c.y == 899
      && mapPoint(stretch, stretchClient, {1919, 0}, false, {}, false, c) && c.x == 1599 && c.y == 0
      && mapPoint(stretch, stretchClient, {0, 1079}, false, {}, false, c) && c.x == 0 && c.y == 899
      && mapPoint(stretch, stretchClient, {480, 300}, false, {}, false, c) && c.x == 400 && c.y == 250
      && !mapPoint(stretch, stretchClient, {-1, 0}, false, {}, false, c)
      && !mapPoint(stretch, stretchClient, {1920, 0}, false, {}, false, c)
      && !mapPoint(stretch, stretchClient, {0, -1}, false, {}, false, c)
      && !mapPoint(stretch, stretchClient, {0, 1080}, false, {}, false, c)
      && mapPoint(stretch, stretchClient, {-10, -10}, false, {}, true, c) && c.x == 0 && c.y == 0
      && mapPoint(stretch, stretchClient, {1929, 1089}, false, {}, true, c) && c.x == 1599 && c.y == 899;
  const RECT fitClient{240, 66, 1680, 966};
  const auto fit = ThumbnailPointerMap::fill(ThumbnailFill::Fit, output, fitClient);
  const RECT fitRegion = fit.asrHostRegion(fitClient);
  const RECT fitImage{96, 0, 1824, 1080};
  ok = ok && EqualRect(&fit.image, &fitImage) && EqualRect(&fitRegion, &fitImage)
      && mapPoint(fit, fitClient, {96, 0}, false, {}, false, c) && c.x == 0 && c.y == 0
      && mapPoint(fit, fitClient, {1823, 1079}, false, {}, false, c) && c.x == 1439 && c.y == 899
      && mapPoint(fit, fitClient, {960, 540}, false, {}, false, c) && c.x == 720 && c.y == 450
      && !mapPoint(fit, fitClient, {95, 540}, false, {}, false, c)
      && !mapPoint(fit, fitClient, {1824, 540}, false, {}, false, c)
      && mapPoint(fit, fitClient, {95, 540}, false, {}, true, c) && c.x == 0 && c.y == 450;
  const RECT offClient{0, 66, 1440, 966};
  const auto off = ThumbnailPointerMap::fill(ThumbnailFill::Fit, output, offClient);
  const RECT offRegion = off.asrHostRegion(offClient);
  ok = ok && EqualRect(&off.image, &fitImage)
      && offRegion.left == 0 && offRegion.top == 0 && offRegion.right == 1824 && offRegion.bottom == 1080
      && PtInRect(&offRegion, POINT{0, 66}) && PtInRect(&offRegion, POINT{1823, 1079})
      && !mapPoint(off, offClient, {50, 500}, false, {}, false, c)
      && mapPoint(off, offClient, {96, 0}, false, {}, false, c) && c.x == 0 && c.y == 0
      && mapPoint(off, offClient, {1823, 1079}, false, {}, false, c) && c.x == 1439 && c.y == 899
      && mapPoint(off, offClient, {0, 66}, true, {0, 0}, false, c) && c.x == 0 && c.y == 0
      && mapPoint(off, offClient, {50, 500}, true, {50, 434}, false, c) && c.x == 50 && c.y == 434
      && !mapPoint(off, offClient, {50, 30}, true, {50, -36}, false, c)
      && mapPoint(off, offClient, {50, 30}, true, {50, -36}, true, c) && c.x >= 0 && c.y >= 0;
  const RECT output2{1920, 0, 3840, 1080};
  const RECT client2{1920, 66, 3360, 966};
  const auto fit2 = ThumbnailPointerMap::fill(ThumbnailFill::Fit, output2, client2);
  const RECT fit2Image{2016, 0, 3744, 1080};
  const RECT region2 = fit2.asrHostRegion(client2);
  const RECT local2 = outputLocalRect(region2, output2);
  const RECT local2Expected{0, 0, 1824, 1080};
  ok = ok && EqualRect(&fit2.image, &fit2Image) && EqualRect(&local2, &local2Expected);
  const ThumbnailFill savedFill = g_asrFill;
  g_asrFill = ThumbnailFill::Cover;
  const ThumbnailFill gpuFill = gpuAsrFill();
  g_asrFill = savedFill;
  const auto coverWgc = ThumbnailPointerMap::fill(gpuFill, output, offClient);
  const auto coverDwm = ThumbnailPointerMap::fill(ThumbnailFill::Cover, output, fitClient);
  ok = ok && gpuFill == ThumbnailFill::Fit && EqualRect(&coverWgc.image, &fitImage)
      && !coverDwm.toClient({480, -1}, c) && !coverDwm.toClient({480, 1080}, c);
  if (!ok) { error("combined hit-region probe failed"); return false; }
  std::cout << "combined-hit-region-probe PASS"
      << " window-region=asrHostRegion(image+source)-overlay-local=1"
      << " stretch+fit-union=1 edge-clicks-in-client=1"
      << " bar-cropped-rejected=1 off-center-fit-pointer-not-lost=1"
      << " warped-escape-rejected=1 captured-clamp=1"
      << " cover-wgc-keeps-fit+warn=1"
      << std::endl;
  return true;
}

bool combinedGestureProbe() {
  const MouseForwardState saved = g_mouse;
  struct Restore {
    MouseForwardState state;
    ~Restore() { g_mouse = state; }
  } restore{saved};
  const HWND sentinelGame = reinterpret_cast<HWND>(static_cast<uintptr_t>(0x4100));
  const HWND childOne = reinterpret_cast<HWND>(static_cast<uintptr_t>(0x4101));
  const HWND childTwo = reinterpret_cast<HWND>(static_cast<uintptr_t>(0x4102));
  constexpr DWORD gamePid = 4242;
  const RECT sentinelViewport{11, 22, 611, 422};
  const RECT sentinelVisible{31, 42, 591, 402};
  const RECT sentinelSource{100, 100, 1700, 1000};
  g_mouse = {};
  g_mouse.game = sentinelGame; g_mouse.gamePid = gamePid;
  g_mouse.viewport = sentinelViewport;
  g_mouse.visible = sentinelVisible;
  g_mouse.source = sentinelSource;
  g_mouse.sourceWidth = 1600; g_mouse.sourceHeight = 900;
  g_mouse.buttons = 0; g_mouse.inputTarget = nullptr;
  CombinedOverlayMouse mouse;
  std::vector<MouseEvent> emitted;
  auto emit = [&](const MouseEvent& event) { emitted.push_back(event); };
  auto makeEvent = [&](HWND target, UINT message, WPARAM wparam, LPARAM lparam) {
    return MouseEvent{target, message, wparam, lparam, false, sentinelGame, gamePid, false};
  };
  bool ok = true;

  // Stationary UP latches the press point even when the release arrives drifted.
  emitted.clear();
  MouseEvent down = makeEvent(childOne, WM_LBUTTONDOWN, MK_LBUTTON, MAKELPARAM(320, 250));
  ok = ok && mouse.recordAndDeliver(down, false, nullptr, emit) && emitted.size() == 1 &&
      emitted.back().message == WM_LBUTTONDOWN && emitted.back().lparam == MAKELPARAM(320, 250) &&
      g_mouse.buttons == kLeft && g_mouse.inputTarget == childOne;
  mouse.preReconcileForButton(WM_LBUTTONUP, 0, nullptr, emit); // an up marks its key present
  ok = ok && emitted.size() == 1;
  MouseEvent up = makeEvent(childOne, WM_LBUTTONUP, 0, MAKELPARAM(335, 265));
  ok = ok && mouse.recordAndDeliver(up, false, nullptr, emit) && emitted.size() == 2 &&
      emitted.back().message == WM_LBUTTONUP && emitted.back().lparam == MAKELPARAM(320, 250) &&
      emitted.back().target == childOne && g_mouse.buttons == 0 && g_mouse.inputTarget == nullptr;

  // A drag (intervening move) keeps the event-time release point on the up.
  emitted.clear();
  down = makeEvent(childOne, WM_LBUTTONDOWN, MK_LBUTTON, MAKELPARAM(320, 250));
  ok = ok && mouse.recordAndDeliver(down, false, nullptr, emit);
  MouseEvent move = makeEvent(childOne, WM_MOUSEMOVE, MK_LBUTTON, MAKELPARAM(330, 260));
  ok = ok && mouse.recordAndDeliver(move, false, nullptr, emit) && emitted.size() == 2;
  MouseEvent dragUp = makeEvent(childOne, WM_LBUTTONUP, 0, MAKELPARAM(350, 280));
  ok = ok && mouse.recordAndDeliver(dragUp, false, nullptr, emit) && emitted.size() == 3 &&
      emitted.back().message == WM_LBUTTONUP && emitted.back().lparam == MAKELPARAM(350, 280) &&
      emitted.back().target == childOne && g_mouse.buttons == 0 && g_mouse.inputTarget == nullptr;

  // Per-tick reconcile emits exactly one latched UP; the second emits nothing.
  emitted.clear();
  down = makeEvent(childOne, WM_LBUTTONDOWN, MK_LBUTTON, MAKELPARAM(100, 120));
  ok = ok && mouse.recordAndDeliver(down, false, nullptr, emit);
  const size_t beforeTickReconcile = emitted.size();
  mouse.reconcileKeys(0, nullptr, emit);
  ok = ok && emitted.size() == beforeTickReconcile + 1 &&
      emitted.back().message == WM_LBUTTONUP && emitted.back().target == childOne &&
      emitted.back().lparam == MAKELPARAM(100, 120) && emitted.back().wparam == 0 &&
      g_mouse.buttons == 0 && g_mouse.inputTarget == nullptr;
  const size_t afterFirstTickReconcile = emitted.size();
  mouse.reconcileKeys(0, nullptr, emit);
  ok = ok && emitted.size() == afterFirstTickReconcile;

  // A new DOWN while a button is still held flushes the missed UP first.
  emitted.clear();
  down = makeEvent(childOne, WM_LBUTTONDOWN, MK_LBUTTON, MAKELPARAM(10, 20));
  ok = ok && mouse.recordAndDeliver(down, false, nullptr, emit);
  emitted.clear();
  mouse.preReconcileForButton(WM_LBUTTONDOWN, MK_LBUTTON, nullptr, emit); // new down marks key absent
  ok = ok && emitted.size() == 1 && emitted.back().message == WM_LBUTTONUP &&
      emitted.back().target == childOne && emitted.back().lparam == MAKELPARAM(10, 20) &&
      g_mouse.buttons == 0 && g_mouse.inputTarget == nullptr;
  MouseEvent newDown = makeEvent(childTwo, WM_LBUTTONDOWN, MK_LBUTTON, MAKELPARAM(30, 40));
  ok = ok && mouse.recordAndDeliver(newDown, false, nullptr, emit) && emitted.size() == 2 &&
      emitted[0].message == WM_LBUTTONUP && emitted[0].target == childOne &&
      emitted[1].message == WM_LBUTTONDOWN && emitted[1].target == childTwo &&
      emitted[1].lparam == MAKELPARAM(30, 40) &&
      g_mouse.buttons == kLeft && g_mouse.inputTarget == childTwo;
  // An unmappable UP still emits the latched up to the held target.
  emitted.clear();
  mouse.emitHeldButtonUp(kLeft, nullptr, emit);
  ok = ok && emitted.size() == 1 && emitted.back().message == WM_LBUTTONUP &&
      emitted.back().target == childTwo && emitted.back().lparam == MAKELPARAM(30, 40) &&
      g_mouse.buttons == 0 && g_mouse.inputTarget == nullptr;

  // Capture loss emits one matching UP and clears only button/gesture state;
  // the sentinel g_mouse geometry stays untouched until teardown.
  emitted.clear();
  MouseEvent captureDown = makeEvent(childOne, WM_RBUTTONDOWN, MK_RBUTTON, MAKELPARAM(55, 66));
  ok = ok && mouse.recordAndDeliver(captureDown, false, nullptr, emit);
  emitted.clear();
  mouse.captureLost(nullptr, emit);
  ok = ok && emitted.size() == 1 && emitted.back().message == WM_RBUTTONUP &&
      emitted.back().target == childOne && emitted.back().lparam == MAKELPARAM(55, 66) &&
      emitted.back().wparam == 0 && !mouse.held() && g_mouse.buttons == 0 && g_mouse.inputTarget == nullptr;
  const bool geometryRetained = g_mouse.game == sentinelGame && g_mouse.gamePid == gamePid &&
      EqualRect(&g_mouse.viewport, &sentinelViewport) &&
      EqualRect(&g_mouse.visible, &sentinelVisible) &&
      EqualRect(&g_mouse.source, &sentinelSource) &&
      g_mouse.sourceWidth == 1600 && g_mouse.sourceHeight == 900;
  ok = ok && geometryRetained;
  if (!ok) {
    error("combined gesture probe failed");
    return false;
  }
  std::cout << "combined-gesture-probe PASS"
      << " stationary-up=latched-press-point"
      << " drag-up=release-point"
      << " tick-reconcile=one-up+second-none"
      << " new-down-while-held=missed-up-first"
      << " unmapped-up=latched-held-target"
      << " capture-lost=one-up+geometry-retained"
      << std::endl;
  return true;
}

bool nativeMouseMappingProbe() {
  const auto map = probeThumbnailMap();
  const RECT fitted{96, 0, 1824, 1080};
  const auto leftMonitor = ThumbnailPointerMap::fit({-1920, 0, 0, 1080}, {-1680, 66, -240, 966});
  const bool baseMapping = mapInputAxis(960, 1280, 1920, 96, 144) == 426
      && mapInputAxis(1919, 1280, 1920, 96, 144) == 852
      && mapInputAxis(960, 1280, 1920, 144, 144) == 640
      && mapInputAxis(0, 1280, 1920, 96, 144) == 0
      && mapInputAxis(1919, 1280, 1920, 96, 0) == 1279
      && mapInputAxis(0, 1280, 0, 96, 144) == 0
      && mapInputAxis(-50, 1280, 1920, 96, 144) == 0
      && thumbnailMappingProbe()
      && thumbnailFillMappingProbe() && asrFillSettingProbe() && thumbnailStaleGeometryProbe();
  // One pixel-centre convention, including negative origins and inverse maps.
  POINT back{};
  const bool inverseOk = map.toClient({1823, 1079}, back) && back.x == 1439 && back.y == 899
      && (back = map.toImage(back), back.x == 1823 && back.y == 1079)
      && leftMonitor.toClient({-1440, 300}, back) && back.x == 320 && back.y == 250
      && (back = leftMonitor.toImage(back), back.x == -1440 && back.y == 300)
      && leftMonitor.toClient({-2500, -500}, back, true) && back.x == 0 && back.y == 0;
  const bool eventTimeOk = [&] {
    const HWND game = reinterpret_cast<HWND>(static_cast<uintptr_t>(1));
    const HWND recipient = reinterpret_cast<HWND>(static_cast<uintptr_t>(0x5a5a));
    RECT live = map.source;
    auto read = [&](RECT& r) { r = live; return true; };
    auto resolve = [&](POINT client, POINT& point, bool) {
      point = {map.source.left + client.x, map.source.top + client.y};
      return recipient;
    };
    MouseEvent event{};
    if (!thumbnailMouseEventAtClient(map, {120, 55}, game, 42, WM_MOUSEMOVE, 0, read, resolve, event))
      return false;
    const LPARAM first = event.lparam;
    const LPARAM expectedFirst = MAKELPARAM(map.source.left + 120, map.source.top + 55);
    if (first != expectedFirst) return false;
    Sleep(15); // dispatch may be delayed; the event-time point must not change
    if (event.lparam != first) return false;
    MouseEvent second{};
    if (!thumbnailMouseEventAtClient(map, {900, 700}, game, 42, WM_MOUSEMOVE, 0, read, resolve, second))
      return false;
    if (event.lparam != first || second.lparam == first) return false;
    // Stationary click: matching up uses the latched press point even if the
    // release event-time point drifted.
    ThumbnailGesture gesture;
    MouseEvent down{recipient, WM_LBUTTONDOWN, MK_LBUTTON, MAKELPARAM(320, 250), false, game, 42, true};
    if (!gesture.record(down, true)) return false;
    MouseEvent up{recipient, WM_LBUTTONUP, 0, MAKELPARAM(335, 265), false, game, 42, true};
    if (!gesture.record(up, false) || up.lparam != MAKELPARAM(320, 250) || gesture.recipient()) return false;
    // Drag: a move intervenes, so the up keeps its own event-time release point.
    if (!gesture.record(down, true)) return false;
    MouseEvent move{recipient, WM_MOUSEMOVE, MK_LBUTTON, MAKELPARAM(330, 260), false, game, 42, true};
    if (!gesture.record(move, false)) return false;
    MouseEvent dragUp{recipient, WM_LBUTTONUP, 0, MAKELPARAM(350, 280), false, game, 42, true};
    if (!gesture.record(dragUp, false) || dragUp.lparam != MAKELPARAM(350, 280) || gesture.recipient()) return false;
    if (!gesture.record(down, true)) return false;
    MouseEvent emitted{};
    gesture.reconcile(0, [&](MouseEvent e) { emitted = e; });
    if (emitted.message != WM_LBUTTONUP || emitted.lparam != MAKELPARAM(320, 250)) return false;
    return true;
  }();
  // ASR edge behavior: stretch 1600x900 -> 1920x1080 edges, hit region,
  // click forwarding, and bars/cropped bands never silently mapped.
  const bool edgeAsrOk = [&] {
    const RECT output{0, 0, 1920, 1080}, stretchSource{160, 66, 1760, 966};
    const auto stretch = ThumbnailPointerMap::fill(ThumbnailFill::Stretch, output, stretchSource);
    const RECT stretchRegion = stretch.asrHostRegion(stretchSource);
    POINT client{};
    const bool stretchCorners = EqualRect(&stretch.image, &output) &&
        EqualRect(&stretch.visible, &output) && EqualRect(&stretchRegion, &output) &&
        stretch.toClient({0, 0}, client) && client.x == 0 && client.y == 0 &&
        stretch.toClient({1919, 1079}, client) && client.x == 1599 && client.y == 899 &&
        stretch.toClient({1919, 0}, client) && client.x == 1599 && client.y == 0 &&
        stretch.toClient({0, 1079}, client) && client.x == 0 && client.y == 899 &&
        !stretch.toClient({-1, 0}, client) && !stretch.toClient({1920, 0}, client) &&
        !stretch.toClient({0, -1}, client) && !stretch.toClient({0, 1080}, client) &&
        stretch.toClient({-10, -10}, client, true) && client.x == 0 && client.y == 0 &&
        stretch.toClient({1929, 1089}, client, true) && client.x == 1599 && client.y == 899 &&
        (client = stretch.toImage({0, 0}), client.x == 0 && client.y == 0) &&
        (client = stretch.toImage({1599, 899}), client.x == 1919 && client.y == 1079) &&
        (client = stretch.toImage({1599, 0}), client.x == 1919 && client.y == 0) &&
        (client = stretch.toImage({0, 899}), client.x == 0 && client.y == 1079);
    const HWND game = reinterpret_cast<HWND>(static_cast<uintptr_t>(1));
    const HWND recipient = reinterpret_cast<HWND>(static_cast<uintptr_t>(0x5a5a));
    RECT live = stretch.source;
    auto read = [&](RECT& r) { r = live; return true; };
    auto resolve = [&](POINT c, POINT& point, bool) {
      point = {live.left + c.x, live.top + c.y};
      return recipient;
    };
    bool forwardEdges = true;
    for (const POINT visual : {POINT{0, 0}, POINT{1919, 0}, POINT{0, 1079}, POINT{1919, 1079}}) {
      MouseEvent event{};
      if (!thumbnailMouseEvent(stretch, visual, false, game, 42, WM_LBUTTONDOWN, MK_LBUTTON,
              read, resolve, event)) forwardEdges = false;
      const LONG cx = GET_X_LPARAM(event.lparam) - live.left;
      const LONG cy = GET_Y_LPARAM(event.lparam) - live.top;
      if (event.target != recipient || cx < 0 || cx >= 1600 || cy < 0 || cy >= 900) forwardEdges = false;
      const ThumbnailHitTest hit = thumbnailHitTest(false, PtInRect(&stretchRegion, visual) != FALSE);
      if (!hit.host || hit.below) forwardEdges = false;
    }
    MouseEvent rejected{};
    const bool barsRejected = !stretch.toClient({-5, 500}, client) &&
        !thumbnailMouseEvent(stretch, {-5, 500}, false, game, 42, WM_LBUTTONDOWN, MK_LBUTTON,
            read, resolve, rejected) &&
        !thumbnailMouseEvent(stretch, {1925, 500}, false, game, 42, WM_LBUTTONDOWN, MK_LBUTTON,
            read, resolve, rejected);
    // Fit 1440x900 at the left edge: image is x=96..1824, so the source client
    // overlaps the left bar. The ASR host region unions the source client so
    // the warped pointer never falls outside the host.
    const RECT fitSource{0, 66, 1440, 966};
    const auto fit = ThumbnailPointerMap::fill(ThumbnailFill::Fit, output, fitSource);
    const RECT fitImage{96, 0, 1824, 1080};
    const RECT fitRegion = fit.asrHostRegion(fitSource);
    const bool fitOverlap = EqualRect(&fit.image, &fitImage) && fitRegion.left == 0 &&
        fitRegion.right >= 1824 && PtInRect(&fitRegion, POINT{0, 66}) &&
        PtInRect(&fitRegion, POINT{1823, 1079}) &&
        !fit.toClient({50, 500}, client) &&
        !thumbnailMouseEvent(fit, {50, 500}, false, game, 42, WM_LBUTTONDOWN, MK_LBUTTON,
            read, resolve, rejected);
    // Fit centered: bar points stay rejected and are never clamped/forwarded;
    // the host region covers the whole image.
    const RECT centeredSource{240, 66, 1680, 966};
    const auto centered = ThumbnailPointerMap::fill(ThumbnailFill::Fit, output, centeredSource);
    const RECT centeredRegion = centered.asrHostRegion(centeredSource);
    const bool fitCentered = EqualRect(&centeredRegion, &fitImage) &&
        !centered.toClient({95, 540}, client) && !centered.toClient({1824, 540}, client) &&
        !thumbnailMouseEvent(centered, {95, 540}, false, game, 42, WM_LBUTTONDOWN, MK_LBUTTON,
            read, resolve, rejected) &&
        !thumbnailMouseEvent(centered, {1824, 540}, false, game, 42, WM_LBUTTONDOWN, MK_LBUTTON,
            read, resolve, rejected);
    // Cover: full visible output is the hit region; cropped source bands are
    // rejected while visible edges map inside the client.
    const RECT coverSource{240, 66, 1680, 966};
    const auto cover = ThumbnailPointerMap::fill(ThumbnailFill::Cover, output, coverSource);
    const RECT coverRegion = cover.asrHostRegion(coverSource);
    const bool coverOk = EqualRect(&cover.visible, &output) && EqualRect(&coverRegion, &output) &&
        cover.toClient({0, 0}, client) && client.x == 0 && client.y == 45 &&
        cover.toClient({1919, 1079}, client) && client.x == 1439 && client.y == 854 &&
        !cover.toClient({480, -1}, client) && !cover.toClient({480, 1080}, client) &&
        !thumbnailMouseEvent(cover, {480, -30}, false, game, 42, WM_LBUTTONDOWN, MK_LBUTTON,
            read, resolve, rejected);
    return stretchCorners && forwardEdges && barsRejected && fitOverlap && fitCentered && coverOk;
  }();
  // Combined ASR+AIS pointer mapping: unwarped overlay coordinates map through
  // the stretch image band to game client coordinates; warped input reads the
  // native game client position (GetCursorPos + ScreenToClient) and passes it
  // through unchanged (overlay lParam is ignored while warped).
  const bool combinedMapOk = [&] {
    const RECT viewport{0, 0, 1920, 1080};
    const RECT visible{0, 0, 1920, 1080};
    const RECT source{160, 66, 1760, 966};
    POINT out{};
    const bool unwarped = combinedMapOverlayPoint(viewport, visible, source, 1600, 900, 96, 96,
        {368, 227}, false, {}, false, out) && out.x == 307 && out.y == 189;
    const bool warped = combinedMapOverlayPoint(viewport, visible, source, 1600, 900, 96, 96,
        {208, 161}, true, {208, 161}, false, out) && out.x == 208 && out.y == 161;
    return unwarped && warped;
  }();
  const bool passed = baseMapping && inverseOk && eventTimeOk && edgeAsrOk && combinedMapOk;
  if (!passed) error("DPI-aware mouse mapping probe failed");
  else std::cout << "Mouse mapping probe passed: pixel-centre map/inverse/negative, event-time points, stationary press point, drag release point; edges=stretch-corners+host-region-covers-image+source-union+edge-clicks-forwarded+bars-cropped-rejected; combined-map=unwarped(368,227)->(307,189)+warped-native(208,161)->(208,161).\n";
  return passed;
}

struct DispatcherStallTarget {
  std::atomic<HWND> hwnd{nullptr};
  std::atomic<bool> stall{false};
  std::atomic<bool> quit{false};
  std::atomic<bool> ready{false};
  std::atomic<bool> blockFirstButton{false};
  std::atomic<bool> inBlockedButton{false};
  std::atomic<bool> releaseBlockedButton{false};
  std::mutex mutex;
  std::vector<std::pair<UINT, LPARAM>> received;
  std::thread thread;
  static LRESULT CALLBACK proc(HWND h, UINT message, WPARAM wparam, LPARAM lparam) {
    if (message == WM_NCCREATE) {
      SetWindowLongPtrW(h, GWLP_USERDATA, reinterpret_cast<LONG_PTR>(
          reinterpret_cast<CREATESTRUCTW*>(lparam)->lpCreateParams));
      return TRUE;
    }
    auto* self = reinterpret_cast<DispatcherStallTarget*>(GetWindowLongPtrW(h, GWLP_USERDATA));
    if (self && self->blockFirstButton.load() && message == WM_LBUTTONDOWN) {
      self->blockFirstButton.store(false);
      self->inBlockedButton.store(true);
      while (!self->releaseBlockedButton.load()) Sleep(1);
    }
    if (self && (message == WM_MOUSEMOVE || message == WM_LBUTTONDOWN || message == WM_LBUTTONUP ||
        message == WM_RBUTTONDOWN || message == WM_RBUTTONUP || message == WM_MBUTTONDOWN ||
        message == WM_MBUTTONUP || message == WM_XBUTTONDOWN || message == WM_XBUTTONUP ||
        message == WM_MOUSEWHEEL || message == WM_MOUSEHWHEEL)) {
      std::lock_guard<std::mutex> lock(self->mutex);
      self->received.emplace_back(message, lparam);
    }
    if (message == WM_CLOSE) { PostQuitMessage(0); return 0; }
    return DefWindowProcW(h, message, wparam, lparam);
  }
  bool start() {
    thread = std::thread([this] {
      WNDCLASSW wc{};
      wc.lpfnWndProc = proc; wc.hInstance = GetModuleHandleW(nullptr);
      wc.lpszClassName = L"ArcPowerDispatcherStallTargetV1";
      if (!RegisterClassW(&wc) && GetLastError() != ERROR_CLASS_ALREADY_EXISTS) return;
      const HWND created = CreateWindowExW(0, wc.lpszClassName, L"", WS_POPUP, 0, 0, 1, 1,
          nullptr, nullptr, wc.hInstance, this);
      if (!created) return;
      hwnd = created;
      ready = true;
      MSG message{};
      while (!quit.load()) {
        if (stall.load()) { Sleep(2); continue; }
        bool any = false;
        while (PeekMessageW(&message, nullptr, 0, 0, PM_REMOVE)) {
          any = true;
          TranslateMessage(&message);
          DispatchMessageW(&message);
        }
        if (!any) Sleep(1);
      }
      if (IsWindow(created)) DestroyWindow(created);
    });
    for (int attempt = 0; attempt < 2000 && !ready.load(); ++attempt) Sleep(1);
    return hwnd.load() != nullptr;
  }
  void stop() {
    quit = true;
    if (thread.joinable()) thread.join();
  }
  void clearReceived() {
    std::lock_guard<std::mutex> lock(mutex);
    received.clear();
  }
  std::vector<std::pair<UINT, LPARAM>> snapshot() {
    std::lock_guard<std::mutex> lock(mutex);
    return received;
  }
  bool waitForMessages(size_t count, int timeoutMs) {
    const auto deadline = std::chrono::steady_clock::now() + std::chrono::milliseconds(timeoutMs);
    while (std::chrono::steady_clock::now() < deadline) {
      if (snapshot().size() >= count) return true;
      Sleep(2);
    }
    return snapshot().size() >= count;
  }
};

bool nativeMouseDispatcherProbe() {
  const HWND target = reinterpret_cast<HWND>(static_cast<uintptr_t>(0x1234));
  std::deque<MouseEvent> queue;
  size_t dropped{}, coalesced{};
  ThumbnailGesture gesture;
  const HWND boundGame = reinterpret_cast<HWND>(static_cast<uintptr_t>(0x2000));
  auto send = [&](UINT msg, WPARAM keys, bool wantsDouble = true) {
    MouseEvent edge{target, msg, keys, MAKELPARAM(320, 250), false, boundGame, 4242, true};
    if (!gesture.record(edge, wantsDouble)) return false;
    queue.push_back(edge);
    return true;
  };
  auto emit = [&](MouseEvent edge) { queue.push_back(edge); };
  if (!send(WM_LBUTTONDOWN, MK_LBUTTON) || !send(WM_RBUTTONDOWN, MK_RBUTTON | MK_LBUTTON)) return false;
  // Lost left up outside, already back inside with right held. Neither cursor
  // position nor a second poll may mask or duplicate the original child's up.
  const auto map = probeThumbnailMap();
  POINT client{};
  if (map.toClient({0, 300}, client) || !map.toClient({1200, 300}, client)) return false;
  gesture.reconcile(MK_RBUTTON, emit);
  gesture.reconcile(MK_RBUTTON, emit);
  if (queue.size() != 3 || queue.back().message != WM_LBUTTONUP || queue.back().target != target || queue.back().gameRoot != boundGame ||
      queue.back().lparam != MAKELPARAM(320, 250) || queue.back().wparam != MK_RBUTTON ||
      !gesture.recipient() || send(WM_LBUTTONUP, MK_RBUTTON) || !send(WM_RBUTTONUP, 0) || gesture.recipient()) return false;
  queue.clear();
  for (const auto& b : kButtonMessages) {
    for (UINT msg : {b.down, b.up, b.twice, b.up})
      if (!send(msg, MAKEWPARAM(msg == b.up ? 0 : b.key, b.xbutton))) return false;
    if (queue.size() != 4 || queue[2].message != b.twice || gesture.recipient()
        || !send(b.twice, MAKEWPARAM(b.key, b.xbutton), false) || queue.back().message != b.down) return false;
    gesture.reconcile(0, emit);
    if (queue.back().message != b.up || HIWORD(queue.back().wparam) != b.xbutton) return false;
    queue.clear();
  }
  queue.clear();
  for (UINT msg : {WM_LBUTTONDOWN, WM_LBUTTONUP, WM_MOUSEWHEEL}) {
    MouseEvent event{};
    const auto rootAt96Dpi = [&](POINT, POINT& point, bool wheel) {
      if (!wheel) { point.x -= 240; point.y -= 66; }
      return target;
    };
    if (!thumbnailMouseEvent(probeThumbnailMap(), {480, 300}, false, target, 4242, msg,
        msg == WM_LBUTTONDOWN ? MK_LBUTTON : msg == WM_MOUSEWHEEL ? MAKEWPARAM(0, WHEEL_DELTA) : 0,
        [](RECT& live) { live = probeThumbnailMap().source; return true; }, rootAt96Dpi, event)) return false;
    enqueueBoundedMouseMove(queue, event, 2, dropped, coalesced);
  }
  if (queue.size() != 3 || queue[0].message != WM_LBUTTONDOWN || queue[1].message != WM_LBUTTONUP ||
      queue[0].lparam != MAKELPARAM(320, 250) || queue[1].lparam != queue[0].lparam ||
      queue[2].lparam != MAKELPARAM(560, 316) || !queue[0].foregroundOnly) return false;
  queue.clear();
  enqueueBoundedMouseMove(queue, {target, WM_MOUSEMOVE, 0, 1, false}, 2, dropped, coalesced);
  enqueueBoundedMouseMove(queue, {target, WM_MOUSEMOVE, 0, 2, false}, 2, dropped, coalesced);
  if (queue.size() != 1 || queue.front().lparam != 2 || coalesced != 1) {
    error("mouse dispatcher probe failed: adjacent move was not coalesced to latest position");
    return false;
  }

  enqueueBoundedMouseMove(queue, {target, WM_LBUTTONDOWN, MK_LBUTTON, 3, false}, 2, dropped, coalesced);
  enqueueBoundedMouseMove(queue, {target, WM_MOUSEMOVE, MK_LBUTTON, 4, false}, 2, dropped, coalesced);
  enqueueBoundedMouseMove(queue, {target, WM_LBUTTONUP, 0, 5, false}, 2, dropped, coalesced);
  enqueueBoundedMouseMove(queue, {target, WM_MOUSEWHEEL, MAKEWPARAM(0, WHEEL_DELTA), 6, false}, 2, dropped, coalesced);
  enqueueBoundedMouseMove(queue, {target, WM_MOUSEMOVE, 0, 7, false}, 2, dropped, coalesced);
  const std::vector<MouseEvent> transitions = [&] {
    std::vector<MouseEvent> result;
    for (const auto& event : queue)
      if (event.message == WM_LBUTTONDOWN || event.message == WM_LBUTTONUP || event.message == WM_MOUSEWHEEL)
        result.push_back(event);
    return result;
  }();
  const bool transitionsPreserved = transitions.size() == 3
      && transitions[0].message == WM_LBUTTONDOWN && transitions[0].wparam == MK_LBUTTON && transitions[0].lparam == 3
      && transitions[1].message == WM_LBUTTONUP && transitions[1].wparam == 0 && transitions[1].lparam == 5
      && transitions[2].message == WM_MOUSEWHEEL && transitions[2].wparam == MAKEWPARAM(0, WHEEL_DELTA) && transitions[2].lparam == 6;
  const bool bounded = static_cast<size_t>(std::count_if(queue.begin(), queue.end(), [](const MouseEvent& event) {
    return event.message == WM_MOUSEMOVE && !event.releaseAll;
  })) <= 2;
  const bool releasePreserved = [&] {
    std::deque<MouseEvent> releaseQueue{{target, 0, 0, 8, true}};
    enqueueBoundedMouseMove(releaseQueue, {target, WM_MOUSEMOVE, 0, 9, false}, 1, dropped, coalesced);
    return releaseQueue.size() == 2 && releaseQueue.front().releaseAll;
  }();
  const bool pruneGate = !mouseEventPrunesHeldTargets(WM_MOUSEMOVE, false)
      && mouseEventPrunesHeldTargets(WM_MOUSEMOVE, true)
      && mouseEventPrunesHeldTargets(WM_LBUTTONDOWN, false)
      && mouseEventPrunesHeldTargets(WM_LBUTTONUP, false)
      && mouseEventPrunesHeldTargets(WM_RBUTTONDOWN, true)
      && mouseEventPrunesHeldTargets(WM_MOUSEWHEEL, false)
      && mouseEventPrunesHeldTargets(0, true);
  const HWND gameRoot = reinterpret_cast<HWND>(static_cast<uintptr_t>(0x2000));
  const HWND childOne = reinterpret_cast<HWND>(static_cast<uintptr_t>(0x2001));
  const HWND childTwo = reinterpret_cast<HWND>(static_cast<uintptr_t>(0x2002));
  const HWND otherRoot = reinterpret_cast<HWND>(static_cast<uintptr_t>(0x3000));
  const HWND otherChild = reinterpret_cast<HWND>(static_cast<uintptr_t>(0x3001));
  constexpr DWORD gamePid = 4242, otherPid = 8484;
  const bool identityValidation = windowIdentityMatches(true, gamePid, gameRoot, gameRoot, gamePid)
      && !windowIdentityMatches(true, 0, gameRoot, gameRoot, gamePid)
      && !windowIdentityMatches(true, gamePid, gameRoot, nullptr, gamePid)
      && !windowIdentityMatches(true, otherPid, gameRoot, gameRoot, gamePid)
      && !windowIdentityMatches(true, gamePid, otherRoot, gameRoot, gamePid)
      && !windowIdentityMatches(false, gamePid, gameRoot, gameRoot, gamePid);
  const SteadyTime sharedDeadline = std::chrono::steady_clock::now() + std::chrono::milliseconds(500);
  const bool sharedDeadlineSelected = selectCleanupDeadline(sharedDeadline - std::chrono::milliseconds(80), true, sharedDeadline) == sharedDeadline
      && selectCleanupDeadline(sharedDeadline - std::chrono::milliseconds(20), true, sharedDeadline) == sharedDeadline
      && selectCleanupDeadline(sharedDeadline - std::chrono::milliseconds(80), false, sharedDeadline) == sharedDeadline - std::chrono::milliseconds(80);
  const std::deque<MouseEvent> queuedRelease{{gameRoot, 0, 0, 0, true, gameRoot, gamePid}};
  const bool releaseDeduped = releaseAlreadyScheduled(queuedRelease, false, nullptr, 0, gameRoot, gamePid)
      && releaseAlreadyScheduled({}, true, gameRoot, gamePid, gameRoot, gamePid)
      && !releaseAlreadyScheduled({}, false, nullptr, 0, gameRoot, gamePid);
  std::deque<MouseEvent> treeQueue{
      {childOne, WM_MOUSEMOVE, 0, 10, false, gameRoot, gamePid},
      {childOne, WM_LBUTTONDOWN, MK_LBUTTON, 11, false, gameRoot, gamePid},
      {otherChild, WM_MOUSEWHEEL, 12, 13, false, otherRoot, otherPid},
      {gameRoot, 0, 0, 14, true, gameRoot, gamePid},
      {childTwo, WM_RBUTTONUP, 0, 15, false, gameRoot, gamePid}};
  eraseQueuedGameEvents(treeQueue, gameRoot, gamePid);
  const bool gameEventsCleared = treeQueue.size() == 2 && treeQueue[0].target == otherChild
      && treeQueue[1].releaseAll && treeQueue[1].gameRoot == gameRoot && treeQueue[1].processId == gamePid;
  const std::unordered_map<HWND, HeldButtonsState> held{
      {childOne, {gameRoot, gamePid, kLeft | kX1, 111}},
      {childTwo, {gameRoot, gamePid, kRight, 222}},
      {otherChild, {otherRoot, otherPid, kMiddle, 333}}};
  const auto releaseTargets = heldTargetsForGame(held, gameRoot, gamePid);
  const bool allChildrenReleased = releaseTargets.size() == 2
      && std::find(releaseTargets.begin(), releaseTargets.end(), childOne) != releaseTargets.end()
      && std::find(releaseTargets.begin(), releaseTargets.end(), childTwo) != releaseTargets.end();
  const bool perTargetReleaseCoordinates = heldClientPointForTarget(held, childOne, gameRoot, gamePid) == 111
      && heldClientPointForTarget(held, childTwo, gameRoot, gamePid) == 222
      && heldClientPointForTarget(held, otherChild, gameRoot, gamePid) == 0;
  std::vector<std::pair<HWND, DWORD>> knownGames{{gameRoot, gamePid}, {otherRoot, otherPid}};
  forgetGameWithoutHeldButtons(knownGames, held, gameRoot, gamePid);
  const bool retainedUntilReleased = knownGames.size() == 2;
  forgetGameWithoutHeldButtons(knownGames, {}, gameRoot, gamePid);
  const bool prunedAfterRelease = knownGames.size() == 1 && knownGames.front() == std::make_pair(otherRoot, otherPid);
  if (dropped != 1 || !transitionsPreserved || !bounded || !releasePreserved || !pruneGate
      || !gameEventsCleared || !allChildrenReleased || !retainedUntilReleased || !prunedAfterRelease
      || !identityValidation || !sharedDeadlineSelected || !releaseDeduped || !perTargetReleaseCoordinates) {
    error("mouse dispatcher probe failed: bounded backlog changed a button/wheel/release event");
    return false;
  }
  // ------------------------------------------------ stalled target reliability
  bool stallProbeOk = true;
  {
    DispatcherStallTarget target;
    if (!target.start()) stallProbeOk = false;
    if (stallProbeOk) {
      MouseDispatcher dispatcher;
      const HWND game = target.hwnd.load();
      const DWORD pid = GetCurrentProcessId();
      dispatcher.enqueue({game, WM_LBUTTONDOWN, MK_LBUTTON, MAKELPARAM(10, 20), false, game, pid, false});
      if (!target.waitForMessages(1, 800)) { stallProbeOk = false; std::cerr << "dispatcher detail: down not received" << std::endl; }
      MouseDispatcher::ProbeStats stats = dispatcher.statsFor(game);
      if (stats.held != kLeft || stats.posted) { stallProbeOk = false; std::cerr << "dispatcher detail: after down held=" << stats.held << " posted=" << stats.posted << std::endl; }
      // Stall the target past both bounded sends; the up must fall back to
      // ordered posting, clear held state, and arrive after the down.
      target.stall = true;
      Sleep(20);
      dispatcher.enqueue({game, WM_LBUTTONUP, 0, MAKELPARAM(10, 20), false, game, pid, false});
      const auto upDeadline = std::chrono::steady_clock::now() + std::chrono::milliseconds(900);
      while (std::chrono::steady_clock::now() < upDeadline) {
        stats = dispatcher.statsFor(game);
        if (stats.held == 0 && stats.timeouts >= 1 && stats.posted) break;
        Sleep(5);
      }
      if (stats.held != 0 || stats.timeouts < 1 || stats.timeoutWarnings != 1 || !stats.posted)
        stallProbeOk = false;
      // A later event while posted mode is sticky must be posted behind the up.
      const LPARAM laterPoint = MAKELPARAM(77, 88);
      dispatcher.enqueue({game, WM_RBUTTONDOWN, MK_RBUTTON, laterPoint, false, game, pid, false});
      Sleep(80);
      target.stall = false;
      if (!target.waitForMessages(3, 1500)) stallProbeOk = false;
      const auto received = target.snapshot();
      int downIndex = -1, firstUpIndex = -1, laterIndex = -1;
      for (size_t i = 0; i < received.size(); ++i) {
        const auto [message, lparam] = received[i];
        if (message == WM_LBUTTONDOWN && lparam == MAKELPARAM(10, 20) && downIndex < 0) downIndex = static_cast<int>(i);
        if (message == WM_LBUTTONUP && firstUpIndex < 0) firstUpIndex = static_cast<int>(i);
        if (message == WM_RBUTTONDOWN && lparam == laterPoint) laterIndex = static_cast<int>(i);
      }
      if (!(downIndex >= 0 && firstUpIndex > downIndex && laterIndex > firstUpIndex)) {
        stallProbeOk = false;
        std::cerr << "dispatcher detail: order down=" << downIndex << " up=" << firstUpIndex
            << " later=" << laterIndex << " received=" << received.size() << std::endl;
        for (const auto& [m, l] : received)
          std::cerr << "  msg=" << m << " lparam=" << l << std::endl;
      }
      if (stats.held != 0 || stats.timeouts < 1 || stats.timeoutWarnings != 1 || !stats.posted)
        std::cerr << "dispatcher detail: stats held=" << stats.held << " timeouts=" << stats.timeouts
            << " warnings=" << stats.timeoutWarnings << " posted=" << stats.posted << std::endl;
      if (downIndex < 0 && received.empty())
        std::cerr << "dispatcher detail: no received messages; target waited=" << target.waitForMessages(1, 10) << std::endl;
      dispatcher.stop();
    }
    target.stop();
  }
  {
    DispatcherStallTarget target;
    if (!target.start()) stallProbeOk = false;
    if (stallProbeOk) {
      MouseDispatcher dispatcher;
      const HWND game = target.hwnd.load();
      const DWORD pid = GetCurrentProcessId();
      // Two move timeouts while the target never starts the message prove
      // timeout warnings are emitted once per target, not per timeout.
      target.stall = true;
      Sleep(20);
      dispatcher.enqueue({game, WM_MOUSEMOVE, 0, MAKELPARAM(3, 4), false, game, pid, false});
      dispatcher.enqueue({game, WM_MOUSEMOVE, MK_LBUTTON, MAKELPARAM(5, 6), false, game, pid, false});
      MouseDispatcher::ProbeStats stats;
      const auto moveDeadline = std::chrono::steady_clock::now() + std::chrono::milliseconds(800);
      while (std::chrono::steady_clock::now() < moveDeadline) {
        stats = dispatcher.statsFor(game);
        if (stats.timeouts >= 2) break;
        Sleep(5);
      }
      const bool moveTimeoutsWarnOnce = stats.timeouts == 2 && stats.timeoutWarnings == 1
          && stats.held == 0 && !stats.posted && stats.droppedDowns == 0 && stats.suppressedUps == 0;
      target.stall = false;
      Sleep(10);
      // Timed-out DOWN that the target has already begun processing (its WndProc
      // is still running): the 200 ms single-attempt send times out, the down is
      // treated as possibly delivered and held, and the target enters sticky
      // posted mode. The matching UP is posted behind the in-flight down, is
      // never suppressed, and arrives exactly once after the down completes.
      target.blockFirstButton = true;
      dispatcher.enqueue({game, WM_LBUTTONDOWN, MK_LBUTTON, MAKELPARAM(5, 6), false, game, pid, false});
      const auto firstDown = std::chrono::steady_clock::now() + std::chrono::milliseconds(1000);
      while (std::chrono::steady_clock::now() < firstDown) {
        stats = dispatcher.statsFor(game);
        if (stats.timeouts >= 3 && stats.held == kLeft && stats.posted) break;
        Sleep(5);
      }
      const bool timeoutDownHeld = stats.timeouts == 3 && stats.timeoutWarnings == 1
          && stats.held == kLeft && stats.posted && stats.droppedDowns == 0 && stats.suppressedUps == 0;
      dispatcher.enqueue({game, WM_LBUTTONUP, 0, MAKELPARAM(5, 6), false, game, pid, false});
      const auto upDeadline = std::chrono::steady_clock::now() + std::chrono::milliseconds(400);
      while (std::chrono::steady_clock::now() < upDeadline) {
        stats = dispatcher.statsFor(game);
        if (stats.held == 0) break;
        Sleep(5);
      }
      const bool upNotSuppressed = stats.held == 0 && stats.suppressedUps == 0
          && stats.droppedDowns == 0 && stats.posted;
      target.releaseBlockedButton = true;
      int downCount = 0, upCount = 0, downIndex = -1, upIndex = -1;
      std::vector<std::pair<UINT, LPARAM>> received;
      const auto resumeDeadline = std::chrono::steady_clock::now() + std::chrono::milliseconds(1500);
      while (std::chrono::steady_clock::now() < resumeDeadline) {
        received = target.snapshot();
        downCount = upCount = 0; downIndex = upIndex = -1;
        for (size_t i = 0; i < received.size(); ++i) {
          const auto [message, lparam] = received[i];
          if (message == WM_LBUTTONDOWN && lparam == MAKELPARAM(5, 6)) {
            ++downCount; if (downIndex < 0) downIndex = static_cast<int>(i);
          } else if (message == WM_LBUTTONUP && lparam == MAKELPARAM(5, 6)) {
            ++upCount; if (upIndex < 0) upIndex = static_cast<int>(i);
          }
        }
        if (downCount >= 1 && upCount >= 1) break;
        Sleep(2);
      }
      const bool orderedDelivered = downCount == 1 && upCount == 1 && downIndex >= 0 && upIndex > downIndex;
      stats = dispatcher.statsFor(game);
      const bool finalStats = stats.timeoutWarnings == 1 && stats.timeouts == 3
          && stats.droppedDowns == 0 && stats.suppressedUps == 0 && stats.posted && stats.held == 0;
      if (!moveTimeoutsWarnOnce || !timeoutDownHeld || !upNotSuppressed || !orderedDelivered || !finalStats) {
        stallProbeOk = false;
        std::cerr << "dispatcher detail2: moveWarn=" << moveTimeoutsWarnOnce
            << " timeoutHeld=" << timeoutDownHeld << " up=" << upNotSuppressed
            << " ordered=" << orderedDelivered << " final=" << finalStats
            << " downCount=" << downCount << " upCount=" << upCount
            << " downIndex=" << downIndex << " upIndex=" << upIndex
            << " held=" << stats.held << " posted=" << stats.posted
            << " timeouts=" << stats.timeouts << " warnings=" << stats.timeoutWarnings
            << " dropped=" << stats.droppedDowns << " suppressed=" << stats.suppressedUps << std::endl;
      }
      dispatcher.stop();
    }
    target.stop();
  }
  {
    // Pre-send queue overflow still drops the down and suppresses its up: hold
    // the worker inside the first send while filling the 32-entry non-move queue.
    DispatcherStallTarget target;
    if (!target.start()) stallProbeOk = false;
    if (stallProbeOk) {
      MouseDispatcher dispatcher;
      const HWND game = target.hwnd.load();
      const DWORD pid = GetCurrentProcessId();
      target.blockFirstButton = true;
      dispatcher.enqueue({game, WM_LBUTTONDOWN, MK_LBUTTON, MAKELPARAM(1, 2), false, game, pid, false});
      const auto blockedDeadline = std::chrono::steady_clock::now() + std::chrono::milliseconds(1000);
      while (std::chrono::steady_clock::now() < blockedDeadline && !target.inBlockedButton.load()) Sleep(1);
      bool overflowDropSuppress = false;
      if (target.inBlockedButton.load()) {
        for (int i = 0; i < 32; ++i)
          dispatcher.enqueue({game, WM_MOUSEWHEEL, MAKEWPARAM(0, WHEEL_DELTA), MAKELPARAM(7, 8), false, game, pid, false});
        dispatcher.enqueue({game, WM_LBUTTONDOWN, MK_LBUTTON, MAKELPARAM(5, 6), false, game, pid, false});
        dispatcher.enqueue({game, WM_LBUTTONUP, 0, MAKELPARAM(5, 6), false, game, pid, false});
        const MouseDispatcher::ProbeStats stats = dispatcher.statsFor(game);
        overflowDropSuppress = stats.droppedDowns == 1 && stats.suppressedUps == 1;
        if (!overflowDropSuppress)
          std::cerr << "dispatcher detail3: dropped=" << stats.droppedDowns
              << " suppressed=" << stats.suppressedUps << std::endl;
      }
      if (!overflowDropSuppress) stallProbeOk = false;
      target.releaseBlockedButton = true;
      dispatcher.stop();
    }
    target.stop();
  }
  if (!stallProbeOk) {
    error("mouse dispatcher probe failed: stalled target dropped or reordered a button/wheel event");
    return false;
  }
  std::cout << "Mouse dispatcher probe passed: (480,300) -> button client (320,250), wheel screen (560,316); bounded moves; transition order; tree clear; multi-child release coordinates; identity/deadline safety; prune=non-move-only; stalled up=posted+ordered+held-clear; timed-out down=possibly-delivered+held+posted+ordered-up; timed-out up=posted+held-clear; timeout=counted+warned-once-per-target; queue-overflow=drop+suppress.\n";
  return true;
}

bool resolveFsrShaderPath(std::wstring& fsrPath) {
  wchar_t modulePath[MAX_PATH * 4]{};
  const DWORD moduleLength = GetModuleFileNameW(nullptr, modulePath, static_cast<DWORD>(std::size(modulePath)));
  if (!moduleLength || moduleLength >= std::size(modulePath)) {
    error("FSR shader probe could not resolve its executable path");
    return false;
  }
  fsrPath.assign(modulePath, moduleLength);
  const size_t separator = fsrPath.find_last_of(L"\\/");
  if (separator == std::wstring::npos) { error("FSR shader probe could not resolve its executable directory"); return false; }
  fsrPath.resize(separator + 1);
  fsrPath += L"fsr1\\ArcPower.Fsr1.hlsl";
  return true;
}

struct FsrPassPlan {
  bool easu;
  bool rcas;
  bool compute() const { return easu || rcas; }
};

FsrPassPlan fsrPassPlan(bool upscale, int sharpness) {
  return FsrPassPlan{upscale, sharpness > 0};
}

// AIS-only (no upscale, sharpness > 0) is one direct RCAS pixel-shader draw to
// the BGRA back buffer: no RGBA16F compute target and no full-screen blit.
// Upscaling keeps the EASU/RCAS compute path; sharpness 0 keeps the copy path.
enum class FsrRenderPath { Copy, DirectRcasPs, Compute };

FsrRenderPath fsrRenderPath(bool upscale, int sharpness) {
  if (upscale) return FsrRenderPath::Compute;
  return sharpness > 0 ? FsrRenderPath::DirectRcasPs : FsrRenderPath::Copy;
}

// Direct sample is limited to the WGC AIS-only DirectRcasPs path; compute
// EASU/RCAS upscale, SET/DDA, ASR and combined cursor routes keep the copy path.
bool directSampleEligible(bool upscale, int sharpness) {
  return g_directSample && fsrRenderPath(upscale, sharpness) == FsrRenderPath::DirectRcasPs;
}

// A direct-sample source crop must be a 1:1 BGRA8 window inside the captured
// texture, matching copyCapturedWindowFrame's validation.
bool directCropValid(const D3D11_TEXTURE2D_DESC& desc, UINT sourceX, UINT sourceY,
    UINT cropWidth, UINT cropHeight) {
  return desc.Format == DXGI_FORMAT_B8G8R8A8_UNORM && cropWidth && cropHeight
      && sourceX <= desc.Width && sourceY <= desc.Height
      && cropWidth <= desc.Width - sourceX && cropHeight <= desc.Height - sourceY;
}

void buildFsrEasuConstants(uint32_t* params, UINT inputWidth, UINT inputHeight, UINT targetWidth, UINT targetHeight) {
  const auto setFloat = [&](size_t index, float value) { params[index] = std::bit_cast<uint32_t>(value); };
  const float invInputWidth = 1.0f / inputWidth, invInputHeight = 1.0f / inputHeight;
  setFloat(0, static_cast<float>(inputWidth) / targetWidth);
  setFloat(1, static_cast<float>(inputHeight) / targetHeight);
  setFloat(2, 0.5f * static_cast<float>(inputWidth) / targetWidth - 0.5f);
  setFloat(3, 0.5f * static_cast<float>(inputHeight) / targetHeight - 0.5f);
  setFloat(4, invInputWidth); setFloat(5, invInputHeight); setFloat(6, invInputWidth); setFloat(7, -invInputHeight);
  setFloat(8, -invInputWidth); setFloat(9, 2.0f * invInputHeight); setFloat(10, invInputWidth); setFloat(11, 2.0f * invInputHeight);
  setFloat(13, 4.0f * invInputHeight);
}

void buildFsrRcasConstants(uint32_t* params, int sharpness) {
  if (sharpness <= 0) return;
  const float stops = static_cast<float>(100 - sharpness) * 0.02f;
  params[16] = std::bit_cast<uint32_t>(std::exp2(-stops));
}

bool fsrShaderCompileProbe() {
  std::wstring fsrPath;
  if (!resolveFsrShaderPath(fsrPath)) return false;
  const UINT flags = D3DCOMPILE_OPTIMIZATION_LEVEL3 | D3DCOMPILE_ENABLE_STRICTNESS;
  const auto compile = [&](const char* entry, const char* profile) {
    ComPtr<ID3DBlob> shader, diagnostics;
    const HRESULT hr = D3DCompileFromFile(fsrPath.c_str(), nullptr, D3D_COMPILE_STANDARD_FILE_INCLUDE,
        entry, profile, flags, 0, &shader, &diagnostics);
    if (SUCCEEDED(hr)) return true;
    std::string detail;
    if (diagnostics && diagnostics->GetBufferPointer() && diagnostics->GetBufferSize()) {
      detail.assign(static_cast<const char*>(diagnostics->GetBufferPointer()), diagnostics->GetBufferSize());
    }
    error("FSR shader probe failed for " + std::string(entry) + (detail.empty() ? "" : ": " + detail));
    return false;
  };
  const bool compiled = compile("VS", "vs_5_0") && compile("EasuPS", "ps_5_0")
      && compile("RcasPS", "ps_5_0") && compile("RcasDirectPS", "ps_5_0")
      && compile("EasuCS", "cs_5_0") && compile("RcasCS", "cs_5_0");
  const bool paths = fsrRenderPath(false, 0) == FsrRenderPath::Copy
      && fsrRenderPath(false, 1) == FsrRenderPath::DirectRcasPs
      && fsrRenderPath(false, 50) == FsrRenderPath::DirectRcasPs
      && fsrRenderPath(false, 100) == FsrRenderPath::DirectRcasPs
      && fsrRenderPath(true, 0) == FsrRenderPath::Compute
      && fsrRenderPath(true, 50) == FsrRenderPath::Compute
      && fsrRenderPath(true, 100) == FsrRenderPath::Compute;
  if (!paths) { error("FSR shader probe failed: render path mapping mismatch"); return false; }
  if (!compiled) return false;
  std::cout << "fsr-shader-probe PASS aisOnlyPath=direct-rcas-ps upscalePath=compute copyPath=copy"
      << " entries=VS,EasuPS,RcasPS,RcasDirectPS,EasuCS,RcasCS" << std::endl;
  return true;
}

float halfToFloat(uint16_t value) {
  const uint32_t sign = static_cast<uint32_t>(value & 0x8000u) << 16;
  uint32_t exponent = (value >> 10) & 0x1Fu;
  uint32_t mantissa = value & 0x3FFu;
  uint32_t bits = 0;
  if (exponent == 0) {
    if (mantissa == 0) {
      bits = sign;
    } else {
      exponent = 113u;
      while ((mantissa & 0x400u) == 0) { mantissa <<= 1; --exponent; }
      mantissa &= 0x3FFu;
      bits = sign | (exponent << 23) | (mantissa << 13);
    }
  } else if (exponent == 31) {
    bits = sign | 0x7F800000u | (mantissa << 13);
  } else {
    bits = sign | ((exponent + 112u) << 23) | (mantissa << 13);
  }
  float result = 0.0f;
  std::memcpy(&result, &bits, sizeof(result));
  return result;
}

bool fsrComputeProbe() {
  try {
    uint32_t easuParams[24]{};
    buildFsrEasuConstants(easuParams, 8, 8, 16, 16);
    const float expectedEasu[16] = {
        0.5f, 0.5f, -0.25f, -0.25f,
        0.125f, 0.125f, 0.125f, -0.125f,
        -0.125f, 0.25f, 0.125f, 0.25f,
        0.0f, 0.5f, 0.0f, 0.0f};
    for (size_t index = 0; index < std::size(expectedEasu); ++index) {
      const float actual = std::bit_cast<float>(easuParams[index]);
      if (!std::isfinite(actual) || std::fabs(actual - expectedEasu[index]) > 1e-7f) {
        throw std::runtime_error("EASU constant mismatch at index " + std::to_string(index));
      }
    }
    uint32_t rcasZero[24]{}, rcasOne[24]{}, rcasFifty[24]{}, rcasHundred[24]{};
    buildFsrRcasConstants(rcasZero, 0);
    buildFsrRcasConstants(rcasOne, 1);
    buildFsrRcasConstants(rcasFifty, 50);
    buildFsrRcasConstants(rcasHundred, 100);
    const float scaleOne = std::bit_cast<float>(rcasOne[16]);
    const float scaleFifty = std::bit_cast<float>(rcasFifty[16]);
    const float scaleHundred = std::bit_cast<float>(rcasHundred[16]);
    if (rcasZero[16] != 0) throw std::runtime_error("sharpness 0 must leave RCAS disabled");
    if (std::fabs(scaleOne - std::exp2(-1.98f)) > 1e-7f) throw std::runtime_error("sharpness 1 must use exp2(-1.98)");
    if (std::fabs(scaleFifty - 0.5f) > 1e-7f) throw std::runtime_error("sharpness 50 must use 0.5");
    if (std::fabs(scaleHundred - 1.0f) > 1e-7f) throw std::runtime_error("sharpness 100 must use 1.0");
    if (fsrPassPlan(true, 0).rcas || fsrPassPlan(false, 0).rcas) throw std::runtime_error("sharpness 0 must skip RCAS");
    if (!fsrPassPlan(true, 1).rcas) throw std::runtime_error("sharpness 1 must run RCAS");
    if (fsrPassPlan(false, 50).easu) throw std::runtime_error("no-upscale path must skip EASU");
    if (fsrPassPlan(false, 0).compute()) throw std::runtime_error("no-upscale sharpness 0 must keep the copy path");
    if (fsrRenderPath(false, 0) != FsrRenderPath::Copy) throw std::runtime_error("no-upscale sharpness 0 must select Copy");
    if (fsrRenderPath(false, 50) != FsrRenderPath::DirectRcasPs) throw std::runtime_error("AIS-only must select DirectRcasPs");
    if (fsrRenderPath(true, 50) != FsrRenderPath::Compute) throw std::runtime_error("upscale must select Compute");

    std::wstring fsrPath;
    if (!resolveFsrShaderPath(fsrPath)) return false;
    const D3D_FEATURE_LEVEL featureLevels[] = {D3D_FEATURE_LEVEL_11_0};
    ComPtr<ID3D11Device> device;
    ComPtr<ID3D11DeviceContext> context;
    D3D_FEATURE_LEVEL featureLevel{};
    HRESULT hr = D3D11CreateDevice(nullptr, D3D_DRIVER_TYPE_WARP, nullptr, D3D11_CREATE_DEVICE_BGRA_SUPPORT,
        featureLevels, 1, D3D11_SDK_VERSION, &device, &featureLevel, &context);
    if (FAILED(hr)) throw std::runtime_error("WARP device creation failed (" + formatHex(hr) + ")");
    const auto check = [](HRESULT result, const char* message) {
      if (FAILED(result)) throw std::runtime_error(std::string(message) + " (" + formatHex(result) + ")");
    };

    const UINT fsrFlags = D3DCOMPILE_OPTIMIZATION_LEVEL3 | D3DCOMPILE_ENABLE_STRICTNESS;
    const auto compileFsr = [&](const char* entry, const char* profile) {
      ComPtr<ID3DBlob> blob, diagnostics;
      const HRESULT result = D3DCompileFromFile(fsrPath.c_str(), nullptr, D3D_COMPILE_STANDARD_FILE_INCLUDE,
          entry, profile, fsrFlags, 0, &blob, &diagnostics);
      if (FAILED(result)) {
        std::string detail;
        if (diagnostics && diagnostics->GetBufferPointer() && diagnostics->GetBufferSize()) {
          detail.assign(static_cast<const char*>(diagnostics->GetBufferPointer()), diagnostics->GetBufferSize());
        }
        throw std::runtime_error("compile " + std::string(entry) + " failed" + (detail.empty() ? "" : ": " + detail));
      }
      return blob;
    };
    const ComPtr<ID3DBlob> fsrVsBlob = compileFsr("VS", "vs_5_0");
    const ComPtr<ID3DBlob> easuPsBlob = compileFsr("EasuPS", "ps_5_0");
    const ComPtr<ID3DBlob> rcasPsBlob = compileFsr("RcasPS", "ps_5_0");
    const ComPtr<ID3DBlob> easuCsBlob = compileFsr("EasuCS", "cs_5_0");
    const ComPtr<ID3DBlob> rcasCsBlob = compileFsr("RcasCS", "cs_5_0");
    ComPtr<ID3DBlob> blitVsBlob, blitPsBlob, errors;
    hr = D3DCompile(kShader, sizeof(kShader) - 1, "ArcPowerScreenSharpen", nullptr, nullptr,
        "VS", "vs_4_0", D3DCOMPILE_OPTIMIZATION_LEVEL3, 0, &blitVsBlob, &errors);
    check(hr, "compile blit vertex shader failed");
    hr = D3DCompile(kShader, sizeof(kShader) - 1, "ArcPowerScreenSharpen", nullptr, nullptr,
        "PS", "ps_4_0", D3DCOMPILE_OPTIMIZATION_LEVEL3, 0, &blitPsBlob, &errors);
    check(hr, "compile blit pixel shader failed");

    ComPtr<ID3D11VertexShader> fsrVs, blitVs;
    ComPtr<ID3D11PixelShader> easuPs, rcasPs, blitPs;
    ComPtr<ID3D11ComputeShader> easuCs, rcasCs;
    check(device->CreateVertexShader(fsrVsBlob->GetBufferPointer(), fsrVsBlob->GetBufferSize(), nullptr, &fsrVs), "create FSR vertex shader failed");
    check(device->CreatePixelShader(easuPsBlob->GetBufferPointer(), easuPsBlob->GetBufferSize(), nullptr, &easuPs), "create EasuPS failed");
    check(device->CreatePixelShader(rcasPsBlob->GetBufferPointer(), rcasPsBlob->GetBufferSize(), nullptr, &rcasPs), "create RcasPS failed");
    check(device->CreateComputeShader(easuCsBlob->GetBufferPointer(), easuCsBlob->GetBufferSize(), nullptr, &easuCs), "create EasuCS failed");
    check(device->CreateComputeShader(rcasCsBlob->GetBufferPointer(), rcasCsBlob->GetBufferSize(), nullptr, &rcasCs), "create RcasCS failed");
    check(device->CreateVertexShader(blitVsBlob->GetBufferPointer(), blitVsBlob->GetBufferSize(), nullptr, &blitVs), "create blit vertex shader failed");
    check(device->CreatePixelShader(blitPsBlob->GetBufferPointer(), blitPsBlob->GetBufferSize(), nullptr, &blitPs), "create blit pixel shader failed");

    ComPtr<ID3D11Buffer> constants;
    D3D11_BUFFER_DESC cb{}; cb.ByteWidth = 96; cb.Usage = D3D11_USAGE_DEFAULT; cb.BindFlags = D3D11_BIND_CONSTANT_BUFFER;
    check(device->CreateBuffer(&cb, nullptr, &constants), "create constant buffer failed");
    ComPtr<ID3D11SamplerState> pointSampler, fsrSampler;
    D3D11_SAMPLER_DESC pointDesc{}; pointDesc.Filter = D3D11_FILTER_MIN_MAG_MIP_POINT;
    pointDesc.AddressU = pointDesc.AddressV = pointDesc.AddressW = D3D11_TEXTURE_ADDRESS_CLAMP;
    check(device->CreateSamplerState(&pointDesc, &pointSampler), "create point sampler failed");
    D3D11_SAMPLER_DESC fsrDesc = pointDesc; fsrDesc.Filter = D3D11_FILTER_MIN_MAG_MIP_LINEAR;
    check(device->CreateSamplerState(&fsrDesc, &fsrSampler), "create FSR sampler failed");
    ComPtr<ID3D11RasterizerState> rasterizer;
    D3D11_RASTERIZER_DESC rasterDesc{}; rasterDesc.FillMode = D3D11_FILL_SOLID; rasterDesc.CullMode = D3D11_CULL_NONE; rasterDesc.DepthClipEnable = TRUE;
    check(device->CreateRasterizerState(&rasterDesc, &rasterizer), "create rasterizer failed");

    struct Texture {
      ComPtr<ID3D11Texture2D> texture;
      ComPtr<ID3D11ShaderResourceView> srv;
      ComPtr<ID3D11UnorderedAccessView> uav;
      ComPtr<ID3D11RenderTargetView> rtv;
    };

    const auto createBgraSource = [&](UINT width, UINT height, int pattern, std::vector<uint8_t>& bytes) {
      bytes.resize(static_cast<size_t>(width) * height * 4);
      for (UINT y = 0; y < height; ++y) {
        for (UINT x = 0; x < width; ++x) {
          uint8_t blue, green, red;
          if (pattern == 1) {
            blue = 37; green = 128; red = 201;
          } else {
            const uint32_t value = x * 73u + y * 151u + (x * y) * 17u;
            blue = static_cast<uint8_t>((value + 19u) % 224u + 16u);
            green = static_cast<uint8_t>((value * 3u + 67u + y * 29u) % 224u + 16u);
            red = static_cast<uint8_t>((value * 5u + 131u + x * 43u) % 224u + 16u);
            if ((((x / 2) + (y / 2)) & 1u) == 0u) blue = static_cast<uint8_t>(255u - blue);
          }
          const size_t offset = (static_cast<size_t>(y) * width + x) * 4;
          bytes[offset] = blue; bytes[offset + 1] = green; bytes[offset + 2] = red; bytes[offset + 3] = 255;
        }
      }
      Texture result;
      D3D11_TEXTURE2D_DESC desc{}; desc.Width = width; desc.Height = height; desc.MipLevels = 1; desc.ArraySize = 1;
      desc.Format = DXGI_FORMAT_B8G8R8A8_UNORM; desc.SampleDesc.Count = 1; desc.Usage = D3D11_USAGE_DEFAULT;
      desc.BindFlags = D3D11_BIND_SHADER_RESOURCE;
      D3D11_SUBRESOURCE_DATA initial{}; initial.pSysMem = bytes.data(); initial.SysMemPitch = width * 4;
      check(device->CreateTexture2D(&desc, &initial, &result.texture), "create BGRA8 source failed");
      check(device->CreateShaderResourceView(result.texture.Get(), nullptr, &result.srv), "create BGRA8 source SRV failed");
      return result;
    };

    const auto createRgbaTarget = [&](UINT width, UINT height, bool wantsUav, bool wantsRtv) {
      Texture result;
      D3D11_TEXTURE2D_DESC desc{}; desc.Width = width; desc.Height = height; desc.MipLevels = 1; desc.ArraySize = 1;
      desc.Format = DXGI_FORMAT_R16G16B16A16_FLOAT; desc.SampleDesc.Count = 1; desc.Usage = D3D11_USAGE_DEFAULT;
      desc.BindFlags = D3D11_BIND_SHADER_RESOURCE | (wantsUav ? D3D11_BIND_UNORDERED_ACCESS : 0)
          | (wantsRtv ? D3D11_BIND_RENDER_TARGET : 0);
      check(device->CreateTexture2D(&desc, nullptr, &result.texture), "create RGBA16F target failed");
      check(device->CreateShaderResourceView(result.texture.Get(), nullptr, &result.srv), "create RGBA16F target SRV failed");
      if (wantsUav) check(device->CreateUnorderedAccessView(result.texture.Get(), nullptr, &result.uav), "create RGBA16F target UAV failed");
      if (wantsRtv) check(device->CreateRenderTargetView(result.texture.Get(), nullptr, &result.rtv), "create RGBA16F target RTV failed");
      return result;
    };

    const auto createBgraTarget = [&](UINT width, UINT height) {
      Texture result;
      D3D11_TEXTURE2D_DESC desc{}; desc.Width = width; desc.Height = height; desc.MipLevels = 1; desc.ArraySize = 1;
      desc.Format = DXGI_FORMAT_B8G8R8A8_UNORM; desc.SampleDesc.Count = 1; desc.Usage = D3D11_USAGE_DEFAULT;
      desc.BindFlags = D3D11_BIND_RENDER_TARGET;
      check(device->CreateTexture2D(&desc, nullptr, &result.texture), "create BGRA8 target failed");
      check(device->CreateRenderTargetView(result.texture.Get(), nullptr, &result.rtv), "create BGRA8 target RTV failed");
      return result;
    };

    const auto readRgba = [&](ID3D11Texture2D* source, UINT width, UINT height) {
      D3D11_TEXTURE2D_DESC desc{}; source->GetDesc(&desc);
      desc.Usage = D3D11_USAGE_STAGING; desc.BindFlags = 0; desc.CPUAccessFlags = D3D11_CPU_ACCESS_READ; desc.MiscFlags = 0;
      ComPtr<ID3D11Texture2D> staging;
      check(device->CreateTexture2D(&desc, nullptr, &staging), "create RGBA16F staging texture failed");
      context->CopyResource(staging.Get(), source);
      D3D11_MAPPED_SUBRESOURCE mapped{};
      check(context->Map(staging.Get(), 0, D3D11_MAP_READ, 0, &mapped), "map RGBA16F readback failed");
      std::vector<float> values(static_cast<size_t>(width) * height * 4);
      for (UINT y = 0; y < height; ++y) {
        const auto* row = reinterpret_cast<const uint16_t*>(static_cast<const uint8_t*>(mapped.pData)
            + static_cast<size_t>(y) * mapped.RowPitch);
        for (UINT x = 0; x < width; ++x) {
          for (int channel = 0; channel < 4; ++channel) {
            values[(static_cast<size_t>(y) * width + x) * 4 + channel] = halfToFloat(row[x * 4 + channel]);
          }
        }
      }
      context->Unmap(staging.Get(), 0);
      return values;
    };

    const auto readBgra = [&](ID3D11Texture2D* source, UINT width, UINT height) {
      D3D11_TEXTURE2D_DESC desc{}; source->GetDesc(&desc);
      desc.Usage = D3D11_USAGE_STAGING; desc.BindFlags = 0; desc.CPUAccessFlags = D3D11_CPU_ACCESS_READ; desc.MiscFlags = 0;
      ComPtr<ID3D11Texture2D> staging;
      check(device->CreateTexture2D(&desc, nullptr, &staging), "create BGRA8 staging texture failed");
      context->CopyResource(staging.Get(), source);
      D3D11_MAPPED_SUBRESOURCE mapped{};
      check(context->Map(staging.Get(), 0, D3D11_MAP_READ, 0, &mapped), "map BGRA8 readback failed");
      std::vector<uint8_t> bytes(static_cast<size_t>(width) * height * 4);
      for (UINT y = 0; y < height; ++y) {
        const auto* row = static_cast<const uint8_t*>(mapped.pData) + static_cast<size_t>(y) * mapped.RowPitch;
        std::memcpy(bytes.data() + static_cast<size_t>(y) * width * 4, row, static_cast<size_t>(width) * 4);
      }
      context->Unmap(staging.Get(), 0);
      return bytes;
    };

    const auto runPsPass = [&](ID3D11PixelShader* pixelShader, ID3D11ShaderResourceView* input,
        ID3D11RenderTargetView* outputView, const uint32_t* params, UINT outWidth, UINT outHeight) {
      context->UpdateSubresource(constants.Get(), 0, nullptr, params, 0, 0);
      D3D11_VIEWPORT viewport{0.0f, 0.0f, static_cast<float>(outWidth), static_cast<float>(outHeight), 0.0f, 1.0f};
      context->RSSetState(rasterizer.Get()); context->RSSetViewports(1, &viewport);
      context->OMSetRenderTargets(1, &outputView, nullptr);
      context->VSSetShader(fsrVs.Get(), nullptr, 0); context->PSSetShader(pixelShader, nullptr, 0);
      context->PSSetConstantBuffers(0, 1, constants.GetAddressOf());
      context->PSSetSamplers(0, 1, fsrSampler.GetAddressOf());
      context->PSSetShaderResources(0, 1, &input);
      context->IASetInputLayout(nullptr); context->IASetPrimitiveTopology(D3D11_PRIMITIVE_TOPOLOGY_TRIANGLELIST);
      context->Draw(3, 0);
      ID3D11ShaderResourceView* nullView = nullptr; context->PSSetShaderResources(0, 1, &nullView);
    };

    const auto runCompute = [&](ID3D11ShaderResourceView* source, UINT outWidth, UINT outHeight,
        const FsrPassPlan& plan, const uint32_t* params, Texture& easuTarget, Texture& finalTarget) {
      if (plan.easu && plan.rcas) easuTarget = createRgbaTarget(outWidth, outHeight, true, false);
      finalTarget = createRgbaTarget(outWidth, outHeight, true, false);
      context->UpdateSubresource(constants.Get(), 0, nullptr, params, 0, 0);
      context->CSSetConstantBuffers(0, 1, constants.GetAddressOf());
      context->CSSetSamplers(0, 1, fsrSampler.GetAddressOf());
      const UINT groupsX = (outWidth + 15u) / 16u, groupsY = (outHeight + 15u) / 16u;
      ID3D11UnorderedAccessView* nullUav = nullptr;
      ID3D11ShaderResourceView* nullView = nullptr;
      if (plan.easu) {
        ID3D11ShaderResourceView* input = source;
        ID3D11UnorderedAccessView* outputView = plan.rcas ? easuTarget.uav.Get() : finalTarget.uav.Get();
        context->CSSetShader(easuCs.Get(), nullptr, 0);
        context->CSSetShaderResources(0, 1, &input);
        context->CSSetUnorderedAccessViews(0, 1, &outputView, nullptr);
        context->Dispatch(groupsX, groupsY, 1);
        context->CSSetUnorderedAccessViews(0, 1, &nullUav, nullptr);
        context->CSSetShaderResources(0, 1, &nullView);
      }
      if (plan.rcas) {
        ID3D11ShaderResourceView* input = plan.easu ? easuTarget.srv.Get() : source;
        ID3D11UnorderedAccessView* outputView = finalTarget.uav.Get();
        context->CSSetShader(rcasCs.Get(), nullptr, 0);
        context->CSSetShaderResources(0, 1, &input);
        context->CSSetUnorderedAccessViews(0, 1, &outputView, nullptr);
        context->Dispatch(groupsX, groupsY, 1);
        context->CSSetUnorderedAccessViews(0, 1, &nullUav, nullptr);
        context->CSSetShaderResources(0, 1, &nullView);
      }
      context->CSSetShader(nullptr, nullptr, 0);
      ID3D11Buffer* nullBuffer = nullptr; context->CSSetConstantBuffers(0, 1, &nullBuffer);
      ID3D11SamplerState* nullSampler = nullptr; context->CSSetSamplers(0, 1, &nullSampler);
    };

    const auto blitToBgra = [&](ID3D11ShaderResourceView* source, ID3D11RenderTargetView* outputView,
        UINT width, UINT height, bool clearOutside) {
      if (clearOutside) {
        const float black[4]{0.0f, 0.0f, 0.0f, 1.0f};
        context->ClearRenderTargetView(outputView, black);
      }
      D3D11_VIEWPORT viewport{0.0f, 0.0f, static_cast<float>(width), static_cast<float>(height), 0.0f, 1.0f};
      context->RSSetState(rasterizer.Get()); context->RSSetViewports(1, &viewport);
      context->OMSetRenderTargets(1, &outputView, nullptr);
      context->VSSetShader(blitVs.Get(), nullptr, 0); context->PSSetShader(blitPs.Get(), nullptr, 0);
      context->PSSetSamplers(0, 1, pointSampler.GetAddressOf());
      context->PSSetShaderResources(0, 1, &source);
      const float blitParams[24]{1.0f / width, 1.0f / height, 0.0f, 0.0f};
      context->UpdateSubresource(constants.Get(), 0, nullptr, blitParams, 0, 0);
      context->PSSetConstantBuffers(0, 1, constants.GetAddressOf());
      context->IASetInputLayout(nullptr); context->IASetPrimitiveTopology(D3D11_PRIMITIVE_TOPOLOGY_TRIANGLELIST);
      context->Draw(3, 0);
      ID3D11ShaderResourceView* nullView = nullptr; context->PSSetShaderResources(0, 1, &nullView);
    };

    const auto caseLabel = [](UINT inWidth, UINT inHeight, UINT outWidth, UINT outHeight, bool upscale, int sharpness) {
      return "case " + std::to_string(inWidth) + "x" + std::to_string(inHeight) + "->"
          + std::to_string(outWidth) + "x" + std::to_string(outHeight) + " upscale="
          + (upscale ? "1" : "0") + " sharpness=" + std::to_string(sharpness);
    };

    struct SizeCase { UINT inWidth, inHeight, outWidth, outHeight; };
    struct SharpCase { bool upscale; int sharpness; };
    const SizeCase sizes[] = {{7, 5, 15, 11}, {13, 9, 27, 19}, {16, 16, 32, 32}, {32, 18, 64, 36}};
    const SharpCase combos[] = {{false, 0}, {false, 50}, {false, 100}, {true, 0}, {true, 1}, {true, 50}, {true, 100}};
    int cases = 0;
    int partialGroups = 0;
    double maxRgbaError = 0.0;
    long double sumRgbaError = 0.0;
    uint64_t rgbaSamples = 0;
    int maxBgraDelta = 0;
    int maxFlatDelta = 0;
    int maxDirectRcasDelta = 0;
    for (const SizeCase& size : sizes) {
      for (const SharpCase& combo : combos) {
        const UINT inWidth = size.inWidth, inHeight = size.inHeight;
        const UINT outWidth = combo.upscale ? size.outWidth : inWidth;
        const UINT outHeight = combo.upscale ? size.outHeight : inHeight;
        const FsrPassPlan plan = fsrPassPlan(combo.upscale, combo.sharpness);
        const std::string label = caseLabel(inWidth, inHeight, outWidth, outHeight, combo.upscale, combo.sharpness);
        if (plan.compute() && (outWidth % 16u != 0u || outHeight % 16u != 0u)) ++partialGroups;
        std::vector<uint8_t> sourceBytes;
        const Texture source = createBgraSource(inWidth, inHeight, 0, sourceBytes);
        ++cases;
        if (!plan.compute()) {
          const Texture compBgra = createBgraTarget(outWidth, outHeight);
          blitToBgra(source.srv.Get(), compBgra.rtv.Get(), outWidth, outHeight, false);
          const auto comp = readBgra(compBgra.texture.Get(), outWidth, outHeight);
          for (size_t index = 0; index < comp.size(); ++index) {
            const int delta = std::abs(static_cast<int>(comp[index]) - static_cast<int>(sourceBytes[index]));
            maxBgraDelta = (std::max)(maxBgraDelta, delta);
            if (delta > 1) throw std::runtime_error(label + " copy fallback mismatch at byte " + std::to_string(index));
          }
          continue;
        }
        uint32_t easuPsParams[24]{};
        buildFsrEasuConstants(easuPsParams, inWidth, inHeight, outWidth, outHeight);
        uint32_t rcasPsParams[24]{};
        buildFsrRcasConstants(rcasPsParams, combo.sharpness);
        uint32_t computeParams[24]{};
        if (plan.easu) buildFsrEasuConstants(computeParams, inWidth, inHeight, outWidth, outHeight);
        if (plan.rcas) buildFsrRcasConstants(computeParams, combo.sharpness);
        Texture refEasu, refFinal;
        if (plan.easu && plan.rcas) {
          refEasu = createRgbaTarget(outWidth, outHeight, false, true);
          runPsPass(easuPs.Get(), source.srv.Get(), refEasu.rtv.Get(), easuPsParams, outWidth, outHeight);
          refFinal = createRgbaTarget(outWidth, outHeight, false, true);
          runPsPass(rcasPs.Get(), refEasu.srv.Get(), refFinal.rtv.Get(), rcasPsParams, outWidth, outHeight);
        } else if (plan.easu) {
          refFinal = createRgbaTarget(outWidth, outHeight, false, true);
          runPsPass(easuPs.Get(), source.srv.Get(), refFinal.rtv.Get(), easuPsParams, outWidth, outHeight);
        } else {
          refFinal = createRgbaTarget(outWidth, outHeight, false, true);
          runPsPass(rcasPs.Get(), source.srv.Get(), refFinal.rtv.Get(), rcasPsParams, outWidth, outHeight);
        }
        Texture compEasu, compFinal;
        runCompute(source.srv.Get(), outWidth, outHeight, plan, computeParams, compEasu, compFinal);
        const auto compRgba = readRgba(compFinal.texture.Get(), outWidth, outHeight);
        const auto refRgba = readRgba(refFinal.texture.Get(), outWidth, outHeight);
        if (compRgba.size() != refRgba.size()) throw std::runtime_error(label + " RGBA16F readback size mismatch");
        for (size_t index = 0; index < compRgba.size(); ++index) {
          const float computed = compRgba[index], reference = refRgba[index];
          if (!std::isfinite(computed) || !std::isfinite(reference)) {
            throw std::runtime_error(label + " non-finite RGBA16F value at component " + std::to_string(index));
          }
          if (index % 4 == 3) {
            if (std::fabs(computed - 1.0f) > 1e-3f || std::fabs(reference - 1.0f) > 1e-3f) {
              throw std::runtime_error(label + " alpha is not 1.0 at pixel " + std::to_string(index / 4));
            }
          }
          const double delta = std::fabs(static_cast<double>(computed) - static_cast<double>(reference));
          maxRgbaError = (std::max)(maxRgbaError, delta);
          sumRgbaError += delta;
          ++rgbaSamples;
        }
        const Texture compBgra = createBgraTarget(outWidth, outHeight);
        const Texture refBgra = createBgraTarget(outWidth, outHeight);
        blitToBgra(compFinal.srv.Get(), compBgra.rtv.Get(), outWidth, outHeight, false);
        blitToBgra(refFinal.srv.Get(), refBgra.rtv.Get(), outWidth, outHeight, false);
        const auto compBytes = readBgra(compBgra.texture.Get(), outWidth, outHeight);
        const auto refBytes = readBgra(refBgra.texture.Get(), outWidth, outHeight);
        for (size_t index = 0; index < compBytes.size(); ++index) {
          const int delta = std::abs(static_cast<int>(compBytes[index]) - static_cast<int>(refBytes[index]));
          maxBgraDelta = (std::max)(maxBgraDelta, delta);
          if (index % 4 == 3 && compBytes[index] != 255) {
            throw std::runtime_error(label + " final alpha is not 255 at pixel " + std::to_string(index / 4));
          }
          if (delta > 1) throw std::runtime_error(label + " final BGRA8 mismatch at byte " + std::to_string(index));
        }
        if (fsrRenderPath(combo.upscale, combo.sharpness) == FsrRenderPath::DirectRcasPs) {
          // AIS-only: the single direct RCAS PS draw to BGRA must match both
          // the RGBA16F RCAS reference and compute+blit within 2 LSB.
          const Texture directBgra = createBgraTarget(outWidth, outHeight);
          runPsPass(rcasPs.Get(), source.srv.Get(), directBgra.rtv.Get(), rcasPsParams, outWidth, outHeight);
          const auto directBytes = readBgra(directBgra.texture.Get(), outWidth, outHeight);
          for (size_t index = 0; index < directBytes.size(); ++index) {
            if (index % 4 == 3 && directBytes[index] != 255) {
              throw std::runtime_error(label + " direct RCAS alpha is not 255 at pixel " + std::to_string(index / 4));
            }
            const int compDelta = std::abs(static_cast<int>(directBytes[index]) - static_cast<int>(compBytes[index]));
            const int refDelta = std::abs(static_cast<int>(directBytes[index]) - static_cast<int>(refBytes[index]));
            const int delta = (std::max)(compDelta, refDelta);
            maxDirectRcasDelta = (std::max)(maxDirectRcasDelta, delta);
            if (delta > 2) throw std::runtime_error(label + " direct RCAS mismatch at byte " + std::to_string(index));
          }
        }
      }
    }

    {
      std::vector<uint8_t> flatBytes;
      const Texture flatSource = createBgraSource(16, 16, 1, flatBytes);
      const UINT outWidth = 32, outHeight = 32;
      uint32_t params[24]{};
      buildFsrEasuConstants(params, 16, 16, outWidth, outHeight);
      buildFsrRcasConstants(params, 50);
      Texture compEasu, compFinal;
      runCompute(flatSource.srv.Get(), outWidth, outHeight, fsrPassPlan(true, 50), params, compEasu, compFinal);
      const Texture flatBgra = createBgraTarget(outWidth, outHeight);
      blitToBgra(compFinal.srv.Get(), flatBgra.rtv.Get(), outWidth, outHeight, false);
      const auto flatOut = readBgra(flatBgra.texture.Get(), outWidth, outHeight);
      for (size_t pixel = 0; pixel < static_cast<size_t>(outWidth) * outHeight; ++pixel) {
        const size_t offset = pixel * 4;
        const int deltas[] = {
            std::abs(static_cast<int>(flatOut[offset]) - 37),
            std::abs(static_cast<int>(flatOut[offset + 1]) - 128),
            std::abs(static_cast<int>(flatOut[offset + 2]) - 201),
            std::abs(static_cast<int>(flatOut[offset + 3]) - 255)};
        for (int delta : deltas) {
          maxFlatDelta = (std::max)(maxFlatDelta, delta);
          if (delta > 1) throw std::runtime_error("flat color check failed at pixel " + std::to_string(pixel));
        }
      }
      ++cases;
    }

    {
      const UINT inWidth = 13, inHeight = 9, outWidth = 27, outHeight = 19;
      const UINT overlayWidth = 40, overlayHeight = 28, left = 3, top = 2;
      std::vector<uint8_t> sourceBytes;
      const Texture source = createBgraSource(inWidth, inHeight, 0, sourceBytes);
      uint32_t easuParams[24]{};
      buildFsrEasuConstants(easuParams, inWidth, inHeight, outWidth, outHeight);
      uint32_t rcasParams[24]{};
      buildFsrRcasConstants(rcasParams, 50);
      uint32_t combinedParams[24]{};
      buildFsrEasuConstants(combinedParams, inWidth, inHeight, outWidth, outHeight);
      buildFsrRcasConstants(combinedParams, 50);
      Texture refEasu = createRgbaTarget(outWidth, outHeight, false, true);
      runPsPass(easuPs.Get(), source.srv.Get(), refEasu.rtv.Get(), easuParams, outWidth, outHeight);
      Texture refFinal = createRgbaTarget(outWidth, outHeight, false, true);
      runPsPass(rcasPs.Get(), refEasu.srv.Get(), refFinal.rtv.Get(), rcasParams, outWidth, outHeight);
      const Texture refBgra = createBgraTarget(outWidth, outHeight);
      blitToBgra(refFinal.srv.Get(), refBgra.rtv.Get(), outWidth, outHeight, false);
      const auto expected = readBgra(refBgra.texture.Get(), outWidth, outHeight);
      Texture compEasu, compFinal;
      runCompute(source.srv.Get(), outWidth, outHeight, fsrPassPlan(true, 50), combinedParams, compEasu, compFinal);
      const Texture compBgra = createBgraTarget(overlayWidth, overlayHeight);
      const float black[4]{0.0f, 0.0f, 0.0f, 1.0f};
      context->ClearRenderTargetView(compBgra.rtv.Get(), black);
      D3D11_VIEWPORT viewport{static_cast<float>(left), static_cast<float>(top),
          static_cast<float>(outWidth), static_cast<float>(outHeight), 0.0f, 1.0f};
      context->RSSetState(rasterizer.Get()); context->RSSetViewports(1, &viewport);
      context->OMSetRenderTargets(1, compBgra.rtv.GetAddressOf(), nullptr);
      context->VSSetShader(blitVs.Get(), nullptr, 0); context->PSSetShader(blitPs.Get(), nullptr, 0);
      context->PSSetSamplers(0, 1, pointSampler.GetAddressOf());
      ID3D11ShaderResourceView* finalView = compFinal.srv.Get();
      context->PSSetShaderResources(0, 1, &finalView);
      const float blitParams[24]{1.0f / outWidth, 1.0f / outHeight, 0.0f, 0.0f};
      context->UpdateSubresource(constants.Get(), 0, nullptr, blitParams, 0, 0);
      context->PSSetConstantBuffers(0, 1, constants.GetAddressOf());
      context->IASetInputLayout(nullptr); context->IASetPrimitiveTopology(D3D11_PRIMITIVE_TOPOLOGY_TRIANGLELIST);
      context->Draw(3, 0);
      ID3D11ShaderResourceView* nullView = nullptr; context->PSSetShaderResources(0, 1, &nullView);
      const auto actual = readBgra(compBgra.texture.Get(), overlayWidth, overlayHeight);
      for (UINT y = 0; y < overlayHeight; ++y) {
        for (UINT x = 0; x < overlayWidth; ++x) {
          const size_t actualOffset = (static_cast<size_t>(y) * overlayWidth + x) * 4;
          const bool inside = x >= left && x < left + outWidth && y >= top && y < top + outHeight;
          if (inside) {
            const size_t expectedOffset = (static_cast<size_t>(y - top) * outWidth + (x - left)) * 4;
            for (int channel = 0; channel < 4; ++channel) {
              const int delta = std::abs(static_cast<int>(actual[actualOffset + channel])
                  - static_cast<int>(expected[expectedOffset + channel]));
              maxBgraDelta = (std::max)(maxBgraDelta, delta);
              if (delta > 1) throw std::runtime_error("viewport blit mismatch at pixel " + std::to_string(x) + "," + std::to_string(y));
            }
          } else if (actual[actualOffset] != 0 || actual[actualOffset + 1] != 0
              || actual[actualOffset + 2] != 0 || actual[actualOffset + 3] != 255) {
            throw std::runtime_error("viewport bars are not opaque black at pixel " + std::to_string(x) + "," + std::to_string(y));
          }
        }
      }
      ++cases;
    }

    const double meanRgbaError = rgbaSamples ? static_cast<double>(sumRgbaError / rgbaSamples) : 0.0;
    const double maxRgbaLimit = 2.0 / 255.0;
    const double meanRgbaLimit = 0.5 / 255.0;
    if (maxRgbaError > maxRgbaLimit + 1e-12 || meanRgbaError > meanRgbaLimit + 1e-12
        || maxBgraDelta > 1 || maxFlatDelta > 1) {
      throw std::runtime_error("parity tolerance exceeded");
    }
    std::cout << "fsr-compute-probe PASS backend=warp cases=" << cases
        << " maxRgba16fError=" << formatFixed(maxRgbaError, 6)
        << " meanRgba16fError=" << formatFixed(meanRgbaError, 6)
        << " maxRgba16fErrorLSB=" << formatFixed(maxRgbaError * 255.0, 3)
        << " maxRgba16fLimit=" << formatFixed(maxRgbaLimit, 6)
        << " meanRgba16fLimit=" << formatFixed(meanRgbaLimit, 6)
        << " maxBgra8Delta=" << maxBgraDelta
        << " maxDirectRcasDelta=" << maxDirectRcasDelta
        << " aisOnlyPath=direct-rcas-ps"
        << " maxFlatColorDelta=" << maxFlatDelta
        << " partialGroups=" << partialGroups
        << " viewportOffset=1"
        << " sharpness0SkipsRcas=1"
        << " sharpness1Scale=" << formatFixed(scaleOne, 6)
        << " sharpness1Stops=1.98" << std::endl;
    return true;
  } catch (const hresult_error& e) {
    error("FSR compute probe failed (HRESULT " + formatHex(e.code().value) + "): " + to_string(e.message()));
    return false;
  } catch (const std::exception& e) {
    error(std::string("FSR compute probe failed: ") + e.what());
    return false;
  }
}

void readCommands() {
  std::string line;
  while (std::getline(std::cin, line)) {
    std::istringstream input(line);
    std::string verb, extra;
    input >> verb;
    if (verb == "STOP" && parseStopCommand(line)) { requestStop(); return; }
    if (verb == "SET") {
      unsigned long long pid = 0;
      int percent = -1;
      if ((input >> pid >> percent) && !(input >> extra) && pid <= MAXDWORD && (pid > 0 || percent == 0) && percent >= 0 && percent <= 100) {
        std::lock_guard<std::mutex> lock(g_commandMutex);
        g_command.pid = static_cast<DWORD>(pid);
        g_command.percent = percent;
      g_command.asr = false;
      g_command.scale = false;
        g_command.expectedCreation = 0;
        ++g_command.revision;
      } else warning("ignored malformed command; expected SET <decimal-pid> <0-100> or STOP");
      continue;
    }
    if (verb == "ASR") {
      DWORD pid{}; unsigned long long creation{};
      if (parseAsrCommand(line, pid, creation)) {
        std::lock_guard<std::mutex> lock(g_commandMutex);
        g_command.pid = pid;
        g_command.percent = 0;
      g_command.asr = pid != 0;
      g_command.scale = false;
        g_command.expectedCreation = creation;
        ++g_command.revision;
      } else warning("ignored malformed command; expected ASR 0, ASR <decimal-pid> <creation-filetime>, or STOP");
      continue;
    }
    if (verb == "SCALE") {
      DWORD pid{}; unsigned long long creation{}; bool upscale{}; int percent{};
      if (parseScaleCommand(line, pid, creation, upscale, percent)) {
        std::lock_guard<std::mutex> lock(g_commandMutex);
        g_command.pid = pid;
        g_command.percent = percent;
        g_command.asr = upscale;
        g_command.scale = pid != 0;
        g_command.expectedCreation = creation;
        ++g_command.revision;
      } else warning("ignored malformed command; expected SCALE <pid> <creation-filetime> <upscale-0-or-1> <sharpness-0-100>, or SCALE 0 0 0 0");
      continue;
    }
    warning("ignored malformed command; expected SET <decimal-pid> <0-100>, ASR <decimal-pid>, SCALE <pid> <creation-filetime> <upscale> <sharpness>, or STOP");
  }
  requestStop();
}

Command currentCommand() {
  std::lock_guard<std::mutex> lock(g_commandMutex);
  return g_command;
}

void pumpMessages() {
  MSG message{};
  while (PeekMessageW(&message, nullptr, 0, 0, PM_REMOVE)) {
    TranslateMessage(&message);
    DispatchMessageW(&message);
  }
}

bool waitForMessages(DWORD timeoutMs) {
  return MsgWaitForMultipleObjectsEx(0, nullptr, timeoutMs, QS_ALLINPUT, MWMO_INPUTAVAILABLE) != WAIT_FAILED;
}

void messageAwareDelay(DWORD durationMs) {
  const auto deadline = std::chrono::steady_clock::now() + std::chrono::milliseconds(durationMs);
  while (!g_stop.load()) {
    const auto now = std::chrono::steady_clock::now();
    if (now >= deadline) break;
    const auto remaining = std::chrono::ceil<std::chrono::milliseconds>(deadline - now).count();
    if (!waitForMessages(static_cast<DWORD>((std::max)(1LL, remaining)))) Sleep(1);
    pumpMessages();
  }
}

unsigned windowsBuildNumber() {
  using RtlGetVersionFn = LONG (WINAPI*)(RTL_OSVERSIONINFOW*);
  HMODULE ntdll = GetModuleHandleW(L"ntdll.dll");
  if (!ntdll) ntdll = LoadLibraryW(L"ntdll.dll");
  if (!ntdll) return 0;
  const auto getVersion = reinterpret_cast<RtlGetVersionFn>(
      reinterpret_cast<void*>(GetProcAddress(ntdll, "RtlGetVersion")));
  if (!getVersion) return 0;
  RTL_OSVERSIONINFOW version{};
  version.dwOSVersionInfoSize = sizeof(version);
  if (getVersion(&version) != 0) return 0;
  return version.dwBuildNumber;
}

// Resolve the dynamic compositor-clock entry point once for the run. The API
// is Windows 11 (build 22000+) only; older builds or a missing export fall
// back to the unchanged source cadence with a report line.
CompositorClock resolveCompositorClock() {
  CompositorClock clock;
  clock.buildNumber = windowsBuildNumber();
  HMODULE dcomp = GetModuleHandleW(L"dcomp.dll");
  if (!dcomp) dcomp = LoadLibraryExW(L"dcomp.dll", nullptr, LOAD_LIBRARY_SEARCH_SYSTEM32);
  WaitForCompositorClockFn wait = nullptr;
  if (dcomp) {
    wait = reinterpret_cast<WaitForCompositorClockFn>(
        reinterpret_cast<void*>(GetProcAddress(dcomp, "DCompositionWaitForCompositorClock")));
  }
  const CompositorClockSupport support = tickClockSupport(clock.buildNumber, wait != nullptr);
  clock.supported = support.supported;
  clock.reason = support.reason;
  if (clock.supported) clock.wait = wait;
  return clock;
}

enum class CompositorTickWait { Tick, Occluded, Timeout, Stopped, Failed };
struct CompositorTickWaitResult { CompositorTickWait outcome{CompositorTickWait::Timeout}; DWORD raw{}; };

// One bounded compositor clock wait. Callers slice it to a few milliseconds
// and pump messages between slices so overlay input, STOP and Alt-Tab stay
// responsive. count is 0, so a tick returns WAIT_OBJECT_0; a non-null dummy
// handle array avoids the Wow64 null-handle thunk issue.
CompositorTickWaitResult waitForCompositorTickSlice(DWORD timeoutMs) {
  if (g_stop.load()) return {CompositorTickWait::Stopped, 0};
  if (!g_compositorClock.supported || !g_compositorClock.wait) return {CompositorTickWait::Failed, 0};
  HANDLE dummyHandles[1] = {nullptr};
  const DWORD result = g_compositorClock.wait(0, dummyHandles, timeoutMs);
  if (result == WAIT_OBJECT_0) return {CompositorTickWait::Tick, result};
  if (result == WAIT_TIMEOUT) return {CompositorTickWait::Timeout, result};
  if (result == kStatusGraphicsPresentOccluded) return {CompositorTickWait::Occluded, result};
  return {CompositorTickWait::Failed, result};
}

bool rectEqual(const RECT& a, const RECT& b) {
  return a.left == b.left && a.top == b.top && a.right == b.right && a.bottom == b.bottom;
}

struct CaptureTiming { double sourceGap{}, age{}, renderCpu{}; };

struct CaptureTimingSummary {
  size_t count{};
  size_t excluded{};
  double minMs{};
  double medianMs{};
  double p95Ms{};
  double p99Ms{};
  double maxMs{};
};

// Pure diagnostic aggregation shared by the run() summary and the capture
// timing probe. Non-positive and NaN samples are treated as unavailable when
// excludeNonPositive is set, matching the original inline filter.
CaptureTimingSummary summarizeCaptureTimingValues(const std::vector<double>& samples, bool excludeNonPositive) {
  std::vector<double> values;
  values.reserve(samples.size());
  for (const double sample : samples) {
    if (excludeNonPositive && !(sample > 0)) continue;
    values.push_back(sample);
  }
  CaptureTimingSummary summary;
  summary.count = values.size();
  summary.excluded = samples.size() - values.size();
  if (values.empty()) return summary;
  std::sort(values.begin(), values.end());
  const auto percentile = [&](double p) {
    return values[static_cast<size_t>((values.size() - 1) * p)];
  };
  summary.minMs = values.front();
  summary.medianMs = percentile(0.50);
  summary.p95Ms = percentile(0.95);
  summary.p99Ms = percentile(0.99);
  summary.maxMs = values.back();
  return summary;
}

CaptureTimingSummary summarizeCaptureTimingField(const std::vector<CaptureTiming>& samples,
    double CaptureTiming::* field) {
  std::vector<double> values;
  values.reserve(samples.size());
  for (const auto& sample : samples) values.push_back(sample.*field);
  return summarizeCaptureTimingValues(values, true);
}

// Diagnostic tick-loop counters (emitted as INFO TICK_STATS under
// ARC_POWER_CAPTURE_STATS=1 in tick mode only). Explains present spacing:
// observed tick rate, hold/skip reasons per tick edge, inferred missed ticks,
// present interval and sub-min-ticks count, render-flush -> GPU-ready delay,
// and time spent outside the compositor wait (work that can cross a tick edge).
struct TickLoopStats {
  unsigned long long waitSlices{}, waitTicks{}, waitTimeouts{}, waitOccluded{}, waitStopped{}, waitFailed{};
  unsigned long long decisions{}, planPresent{}, holdMinTicks{}, holdRenderIncomplete{}, holdNoFrame{},
      holdDuplicate{}, holdSameTick{}, skipOccluded{}, skipStop{}, holdClockUnavailable{};
  unsigned long long outcomePresented{}, outcomeDeferred{}, outcomeOccluded{}, outcomeFailed{};
  unsigned long long missedTicks{};
  unsigned long long tickGaps{}, presentGaps{}, flushToReady{}, flushToReadyExact{};
  // GPU completion query is diagnostic only under GPU-submitted ordering: count
  // presents whose query was still pending and report the flush -> Present age.
  unsigned long long presentQueryReady{}, presentQueryPending{};
  double tickGapSumMs{}, tickGapMaxMs{};
  double presentGapSumMs{}, presentGapMaxMs{}, presentGapMinMs{};
  double flushToReadySumMs{}, flushToReadyMaxMs{};
  double flushToReadyExactSumMs{}, flushToReadyExactMaxMs{};
  double presentQueryAgeSumMs{}, presentQueryAgeMaxMs{};
  double outsideWaitSumMs{}, outsideWaitMaxMs{};
  unsigned long long outsideWaitSamples{};
  double incompleteAgeMaxMs{};
  double decisionSpacingMaxMs{};
  unsigned long long subMinTickPresents{};
  long long firstTickQpc{}, lastTickEdgeQpc{}, lastPresentQpc{}, lastWaitReturnQpc{};
  bool haveWaitReturn{};
  long long renderFlushQpc{};
  bool renderFlushPending{};
};

struct Runtime {
  ComPtr<ID3D11Device> device;
  ComPtr<ID3D11DeviceContext> context;
  ComPtr<ID3D11VertexShader> vertexShader;
  ComPtr<ID3D11VertexShader> fsrVertexShader;
  ComPtr<ID3D11PixelShader> pixelShader;
  ComPtr<ID3D11PixelShader> fsrRcasPixelShader;
  ComPtr<ID3D11PixelShader> fsrRcasDirectPixelShader;
  ComPtr<ID3D11PixelShader> lanczosPixelShader;
  ComPtr<ID3D11ComputeShader> easuComputeShader;
  ComPtr<ID3D11ComputeShader> rcasComputeShader;
  ComPtr<ID3D11Buffer> constants;
  ComPtr<ID3D11SamplerState> sampler;
  ComPtr<ID3D11RasterizerState> rasterizer;
  ComPtr<IDXGIAdapter1> adapter;
  ComPtr<IDXGIOutput> output;
  ComPtr<IDXGIOutputDuplication> duplication;
  RECT outputBounds{};
  DXGI_MODE_ROTATION outputRotation{DXGI_MODE_ROTATION_UNSPECIFIED};
  HWND overlay{};
  bool overlayVisible{};
  ComPtr<IDXGISwapChain> swapChain;
  ComPtr<IDCompositionDevice> compositionDevice;
  ComPtr<IDCompositionTarget> compositionTarget;
  ComPtr<IDCompositionVisual> compositionVisual;
  HANDLE frameLatencyHandle{};
  bool frameAdmitted{};
  bool captureStatsEnabled{};
  unsigned long long captureRenders{}, capturePresents{}, captureBusy{}, captureRetries{};
  // DDA cadence probe (ARC_POWER_DDA_CADENCE=1). Inert unless explicitly
  // enabled; records how often the desktop route acquires and how much wall
  // time it spends waiting, so a future 10-16 ms cadence can be judged from a
  // live run without changing the cadence here.
  bool ddaCadenceEnabled{};
  unsigned long long ddaAcquires{}, ddaFrames{}, ddaTimeouts{}, ddaIdleWaits{};
  long long ddaCadenceStartQpc{};
  long long ddaAcquireTicks{}, ddaIdleWaitTicks{}, ddaPresentTicks{};
  void noteDdaAcquire(long long before, long long after, HRESULT hr) {
    if (!ddaCadenceEnabled) return;
    if (ddaCadenceStartQpc == 0) ddaCadenceStartQpc = before;
    ++ddaAcquires;
    ddaAcquireTicks += after - before;
    if (hr == DXGI_ERROR_WAIT_TIMEOUT) ++ddaTimeouts;
    else if (SUCCEEDED(hr)) ++ddaFrames;
  }
  void noteDdaIdleWait(long long before, long long after) {
    if (!ddaCadenceEnabled) return;
    ++ddaIdleWaits;
    ddaIdleWaitTicks += after - before;
  }
  void reportDdaCadence() {
    if (!ddaCadenceEnabled || ddaCadenceStartQpc == 0) return;
    const double elapsedMs = qpcMs(qpc() - ddaCadenceStartQpc);
    const double acquireMs = qpcMs(ddaAcquireTicks);
    const double idleMs = qpcMs(ddaIdleWaitTicks);
    const double presentMs = qpcMs(ddaPresentTicks);
    const double blockedMs = idleMs + presentMs;
    statusLine("INFO DDA_CADENCE seconds=" + formatFixed(elapsedMs / 1000.0, 3)
        + " acquires=" + std::to_string(ddaAcquires)
        + " frames=" + std::to_string(ddaFrames)
        + " timeouts=" + std::to_string(ddaTimeouts)
        + " acquisitionsPerSecond=" + formatFixed(elapsedMs > 0 ? static_cast<double>(ddaFrames) * 1000.0 / elapsedMs : 0.0, 2)
        + " acquireCallMs=" + formatFixed(acquireMs, 1)
        + " idleWaitMs=" + formatFixed(idleMs, 1)
        + " idleWaits=" + std::to_string(ddaIdleWaits)
        + " presentBlockMs=" + formatFixed(presentMs, 1)
        + " blockedMs=" + formatFixed(blockedMs, 1)
        + " blockedPercent=" + formatFixed(elapsedMs > 0 ? blockedMs * 100.0 / elapsedMs : 0.0, 1));
    ddaCadenceStartQpc = 0;
    ddaAcquires = ddaFrames = ddaTimeouts = ddaIdleWaits = 0;
    ddaAcquireTicks = ddaIdleWaitTicks = ddaPresentTicks = 0;
  }
  // Presenter probe state (--probe-presenter). Every default keeps the probe
  // counters inert on the product path.
  bool probeActive{};
  bool probeNoPresent{};
  bool probeAffinityEnabled{true};
  bool probeSuppressShow{};
  double probePresentedFps{};

  // Presenter selection: auto by default, resolved once per overlay creation.
  PresenterPreference presenterPreference{g_presenterPreference};
  PresenterPath presenterPath{PresenterPath::Legacy};
  // Capture selection for this overlay, set by the route that feeds it.
  CaptureDecision captureDecision{};
  ComPtr<IDXGISwapChain3> flipSwapChain;
  // Flip model rotates back buffers. DX11 exposes the current one through
  // GetBuffer(); this Intel driver keeps the index at 0 and rejects index > 0
  // with DXGI_ERROR_INVALID_CALL, so targets are cached by buffer identity and
  // rebuilt when the exposed buffer changes.
  struct FlipTarget {
    ID3D11Texture2D* texture{};
    ComPtr<ID3D11RenderTargetView> rtv;
    UINT index{};
  };
  std::vector<FlipTarget> flipTargets;
  HWND lastTarget{};
  RECT lastBounds{};
  bool lastAsr{};
  bool lastPaced{};
  unsigned presenterDeviceLostAttempts{};
  unsigned long long presenterPresents{};
  long long presenterStartQpc{};
  // Verified latency and waitable state of the legacy WGC swap chain, read back
  // from DXGI when the presenter was created. Reported in INFO PRESENTER.
  int presenterLatency{};
  bool presenterWaitable{};
  int presenterBuffers{};
  PresentPacing presentPacing;
  // Latest-wins pending-Present state. pendingTimestamp100ns is the WGC
  // SystemRelativeTime of the image currently pending; pendingReplacement is a
  // one-shot marker so beginRenderedFrame skips the discard for a replacement.
  long long pendingTimestamp100ns{};
  long long pendingSinceQpc{};
  long long lastPresentAttemptQpc{};
  long long stagedFrameTimestamp100ns{};
  bool pendingReplacement{};
  // Early WGC frame release ring: each slot holds the capture frame until the
  // D3D11 event query recorded right after CopySubresourceRegion completes.
  // With --direct-sample a slot can also hold a staged capture (submitted ==
  // false) that is read directly by the RCAS draw: its query is ended only
  // after the draw, and pollWgcReleases never releases an unsubmitted slot.
  struct WgcReleaseSlot {
    WindowCapture::Frame frame;
    ComPtr<ID3D11Query> query;
    ComPtr<ID3D11ShaderResourceView> srv;
    bool inUse{};
    bool submitted{};
  };
  static constexpr size_t kWgcReleaseSlots = 2;
  WgcReleaseSlot wgcReleaseRing[kWgcReleaseSlots];
  unsigned long long wgcReleaseTimeouts{};
  unsigned long long wgcFramesReleased{};
  // Direct-sample staged capture (index into wgcReleaseRing, -1 when none):
  // the newest WGC frame waiting to be drawn directly by DirectRcasPs. It
  // occupies one ring slot until the RCAS draw ends its release query, so the
  // ring bound keeps at most 2 of the 3 WGC pool buffers held.
  int stagedDirectSlot{-1};
  UINT directCropX{};
  UINT directCropY{};
  UINT directCropWidth{};
  UINT directCropHeight{};
  unsigned long long directSampleRenders{};
  unsigned long long directSampleFallbacks{};
  bool directSampleFallbackReported{};
  // Diagnostic render-scoped GPU priority (--gpu-priority-scope=render):
  // device + baseline readback captured at init; boost before the render
  // submission on the shared renderPreparedFrame path, bounded wait for the
  // completion query while boosted, restore to baseline before Present.
  // Inert unless scope=render with a rel/abs GPU token.
  ComPtr<IDXGIDevice> gpuPriorityDevice;
  bool gpuPriorityBaselineAvailable{};
  INT gpuPriorityBaseline{};
  bool gpuPriorityBoosted{};
  ComPtr<ID3D11Query> gpuPriorityWaitQuery;
  unsigned long long gpuPriorityBoosts{};
  unsigned long long gpuPriorityRestores{};
  unsigned long long gpuPriorityBoostFailures{};
  unsigned long long gpuPriorityRestoreFailures{};
  unsigned long long gpuPriorityRenderTimeouts{};
  // Diagnostics counters reported in INFO CAPTURE_SUMMARY.
  unsigned long long admissionTimeouts{};
  unsigned long long noCapture16Waits{};
  unsigned long long droppedStaged{};
  unsigned long long maxRingHeld{};
  // Probe-only hook: forces the WGC release query to look pending so the
  // full-ring timeout and reset-recovery paths can be pinned deterministically.
  // Inert on the product path.
  bool probeStallWgcRelease{};
  // Diagnostics: periodic INFO CAPTURE_SUMMARY every kCaptureSummaryMs while an
  // overlay is active, plus INFO COMPOSITION from DWM timing.
  long long summaryStartQpc{};
  bool captureSummaryActive{};
  bool compositionUnavailableReported{};
  // True once a frame has been rendered into the current overlay's back buffer,
  // so a display-cadence tick can re-present that image instead of a blank one.
  // The legacy WGC chain is FLIP_SEQUENTIAL, which preserves buffer contents
  // across Present; a stale-looking duplicate is therefore impossible.
  bool hasRenderedContent{};
  // Tick-cadence presenter state (--present-cadence=tick; legacy WGC chain
  // only). Separate from source/display so their loops and reporting stay
  // byte-identical. tickStaged means cropTexture holds a newest capture not yet
  // rendered; tickHasRenderedFrame means a rendered frame is waiting for a
  // compositor tick. Completion is GPU-submitted ordering: render+flush is
  // submitted before Present and DXGI ordering guarantees it completes before
  // display; tickRenderSubmitted gates presentation, while the GPU event query
  // (tickRenderComplete) is diagnostic only and never blocks Present.
  // tickFrameSerial/tickLastPresentedSerial prevent re-presenting the same
  // sharpened frame.
  bool tickClockFailed{};
  bool tickOccluded{};
  unsigned long long compositorTick{};
  bool tickHasLastPresent{};
  unsigned long long tickLastPresentTick{};
  bool tickStaged{};
  long long tickStagedTimestamp100ns{};
  ComPtr<ID3D11Query> tickRenderQuery;
  bool tickHasRenderedFrame{};
  bool tickRenderSubmitted{};
  bool tickRenderComplete{};
  unsigned long long tickFrameSerial{};
  unsigned long long tickRenderedSerial{};
  bool tickHasLastPresentedSerial{};
  unsigned long long tickLastPresentedSerial{};
  // Compositor clock period used for phase/timing-based min-ticks eligibility
  // (from DwmGetCompositionTimingInfo, refined from the first observed gap).
  // Zero until known: eligibility then falls back to the observed tick counter.
  double tickPeriodMs{};
  long long tickLastPresentEdgeQpc{};
  TickLoopStats tickStats{};

  bool flipPresenter() const { return presenterPath == PresenterPath::Flip; }
  // Display cadence applies to the legacy composition presenter on the WGC path
  // only: that is the one chain with a verified waitable frame-latency gate.
  // The DDA chain and the flip presenter keep their source-paced behaviour.
  bool displayCadence() const {
    return g_presentCadence == PresentCadence::Display && !flipPresenter() && presenterWaitable;
  }
  // Tick cadence is likewise gated to the paced legacy WGC presenter and needs
  // the Windows 11 compositor clock API; otherwise the loop keeps source cadence.
  bool tickCadence() const {
    // Before the first overlay exists (!swapChain) the legacy WGC chain is
    // about to be created, so the first capture must already take the tick
    // path instead of admitting first in the source loop. Once a chain exists,
    // only the verified paced legacy chain has presenterWaitable set.
    return g_presentCadence == PresentCadence::Tick && !flipPresenter()
        && presenterPreference != PresenterPreference::Flip
        && g_compositorClock.supported && !tickClockFailed
        && (presenterWaitable || !swapChain);
  }
  const char* tickClockName() const {
    return (g_compositorClock.supported && !tickClockFailed) ? "compositor" : "unavailable";
  }
  const char* tickFallbackReason() const {
    if (g_presentCadence != PresentCadence::Tick) return nullptr;
    if (!g_compositorClock.supported) return g_compositorClock.reason;
    if (tickClockFailed) return "clock-wait-failed";
    if (!presenterWaitable) return "presenter";
    return nullptr;
  }
  std::string tickReportSuffix() const {
    if (g_presentCadence != PresentCadence::Tick) return {};
    std::string suffix = " minTicks=" + std::to_string(g_presentMinTicks)
        + " clock=" + tickClockName();
    if (const char* fallback = tickFallbackReason()) suffix += std::string(" fallback=") + fallback;
    return suffix;
  }
  void resetTickOverlayState() noexcept {
    tickOccluded = false;
    compositorTick = 0;
    tickHasLastPresent = false;
    tickLastPresentTick = 0;
    tickStaged = false;
    tickStagedTimestamp100ns = 0;
    tickHasRenderedFrame = false;
    tickRenderSubmitted = false;
    tickRenderComplete = false;
    tickFrameSerial = 0;
    tickRenderedSerial = 0;
    tickHasLastPresentedSerial = false;
    tickLastPresentedSerial = 0;
    tickRenderQuery.Reset();
    tickPeriodMs = 0;
    tickLastPresentEdgeQpc = 0;
    tickStats = TickLoopStats{};
  }
  // Tick-loop diagnostics (cheap; counters only, no allocation). Safe to call
  // from any tick loop; a no-op cost outside tick mode.
  void tickNoteWaitArm() {
    const long long now = qpc();
    if (tickStats.haveWaitReturn) {
      const double outside = qpcMs(now - tickStats.lastWaitReturnQpc);
      ++tickStats.outsideWaitSamples;
      tickStats.outsideWaitSumMs += outside;
      if (outside > tickStats.outsideWaitMaxMs) tickStats.outsideWaitMaxMs = outside;
    }
  }
  void tickNoteWaitResult(CompositorTickWait outcome) {
    const long long now = qpc();
    ++tickStats.waitSlices;
    switch (outcome) {
      case CompositorTickWait::Tick: ++tickStats.waitTicks; break;
      case CompositorTickWait::Timeout: ++tickStats.waitTimeouts; break;
      case CompositorTickWait::Occluded: ++tickStats.waitOccluded; break;
      case CompositorTickWait::Stopped: ++tickStats.waitStopped; break;
      case CompositorTickWait::Failed: ++tickStats.waitFailed; break;
    }
    tickStats.lastWaitReturnQpc = now;
    tickStats.haveWaitReturn = true;
  }
  // Records an observed compositor tick edge: advances the tick index, logs the
  // observed edge gap and infers tick edges that occurred while the loop was
  // away from the wait (busy presenting/rendering). The inferred count is
  // diagnostic only; min-ticks eligibility uses the wall-clock phase when the
  // period is known.
  // Poll the GPU render-completion event query between tick waits (cheap
  // GetData DONOTFLUSH) for diagnostics only: it measures the exact flush ->
  // GPU-ready latency without tick quantisation. Under GPU-submitted ordering
  // the tick decision never waits for this query; the frame is already
  // presentable once submitted.
  void tickPollGpuReady() {
    if (tickHasRenderedFrame && !tickRenderComplete) pollTickRenderComplete();
  }
  void tickNoteEdge() {
    const long long now = qpc();
    ++compositorTick;
    if (tickStats.firstTickQpc == 0) tickStats.firstTickQpc = now;
    if (tickStats.lastTickEdgeQpc) {
      const double gap = qpcMs(now - tickStats.lastTickEdgeQpc);
      ++tickStats.tickGaps;
      tickStats.tickGapSumMs += gap;
      if (gap > tickStats.tickGapMaxMs) tickStats.tickGapMaxMs = gap;
      if (tickPeriodMs <= 0.0 && gap > 1.0 && gap < 50.0) tickPeriodMs = gap;
      if (tickPeriodMs > 0.0 && gap > 1.5 * tickPeriodMs) {
        const unsigned long long periods =
            static_cast<unsigned long long>(std::llround(gap / tickPeriodMs));
        if (periods > 1) tickStats.missedTicks += periods - 1;
      }
    }
    tickStats.lastTickEdgeQpc = now;
  }
  std::vector<CaptureTiming> captureTimings;
  std::vector<double> captureSubmissionGaps;
  long long lastCaptureTimestamp{}, lastSubmissionQpc{};
  static long long qpc() { LARGE_INTEGER value{}; QueryPerformanceCounter(&value); return value.QuadPart; }
  static double qpcMs(long long ticks) {
    static const double frequency = [] { LARGE_INTEGER value{}; QueryPerformanceFrequency(&value); return static_cast<double>(value.QuadPart); }();
    return static_cast<double>(ticks) * 1000.0 / frequency;
  }
  void recordCaptureTiming(long long timestamp, long long before, long long after) {
    if (!captureStatsEnabled) return;
    // Diagnostic only. Bound memory and print only after scaling has stopped.
    if (captureTimings.size() < 4096) {
      captureTimings.push_back({lastCaptureTimestamp ? (timestamp - lastCaptureTimestamp) / 10000.0 : 0,
          timestamp > 0 ? qpcMs(before) - timestamp / 10000.0 : -1,
          qpcMs(after - before)});
    }
    lastCaptureTimestamp = timestamp;
  }
  void reportCaptureTimings() {
    if (captureTimings.empty()) return;
    const auto reportSummary = [&](const char* name, const CaptureTimingSummary& summary) {
      if (summary.count) statusLine(std::string("INFO CAPTURE_TIMING metric=") + name + " count="
          + std::to_string(summary.count) + " minMs=" + std::to_string(summary.minMs)
          + " medianMs=" + std::to_string(summary.medianMs) + " p95Ms=" + std::to_string(summary.p95Ms)
          + " p99Ms=" + std::to_string(summary.p99Ms) + " maxMs=" + std::to_string(summary.maxMs));
      if (summary.excluded) statusLine(std::string("INFO CAPTURE_TIMING_EXCLUDED metric=") + name
          + " nonpositiveOrUnavailable=" + std::to_string(summary.excluded));
    };
    reportSummary("selectedSourceTimestampGap",
        summarizeCaptureTimingField(captureTimings, &CaptureTiming::sourceGap));
    reportSummary("captureAgeAtRender",
        summarizeCaptureTimingField(captureTimings, &CaptureTiming::age));
    reportSummary("renderAndPresentCpu",
        summarizeCaptureTimingField(captureTimings, &CaptureTiming::renderCpu));
    reportSummary("acceptedSubmissionGap", summarizeCaptureTimingValues(captureSubmissionGaps, false));
    statusLine("INFO CAPTURE_TIMING_LIMIT capacity=4096 renderSamples=" + std::to_string(captureTimings.size())
        + " renderSamplesOmitted=" + std::to_string(captureRenders > captureTimings.size() ? captureRenders - captureTimings.size() : 0)
        + " submissionGaps=" + std::to_string(captureSubmissionGaps.size()));
  }
  ComPtr<ID3D11RenderTargetView> backBufferRtv;
  ComPtr<ID3D11Texture2D> cropTexture;
  ComPtr<ID3D11ShaderResourceView> cropSrv;
  ComPtr<ID3D11Texture2D> horizontalTexture;
  ComPtr<ID3D11ShaderResourceView> horizontalSrv;
  ComPtr<ID3D11RenderTargetView> horizontalRtv;
  ComPtr<ID3D11Texture2D> scaledTexture;
  ComPtr<ID3D11ShaderResourceView> scaledSrv;
  ComPtr<ID3D11RenderTargetView> scaledRtv;
  ComPtr<ID3D11Texture2D> easuTargetTexture;
  ComPtr<ID3D11ShaderResourceView> easuTargetSrv;
  ComPtr<ID3D11UnorderedAccessView> easuTargetUav;
  ComPtr<ID3D11Texture2D> finalTargetTexture;
  ComPtr<ID3D11ShaderResourceView> finalTargetSrv;
  ComPtr<ID3D11UnorderedAccessView> finalTargetUav;
  ComPtr<ID3D11SamplerState> fsrSampler;
  ComPtr<ID3D11Texture2D> rcasTexture;
  ComPtr<ID3D11ShaderResourceView> rcasSrv;
  ComPtr<ID3D11RenderTargetView> rcasRtv;
  DXGI_FORMAT cropFormat{DXGI_FORMAT_UNKNOWN};
  UINT width{};
  UINT height{};
  RECT viewport{};
  UINT sourceWidth{};
  UINT sourceHeight{};
  RECT sourceBounds{};
  bool hasSourceBounds{};
  bool sourceRefreshPending{};
  bool presentationPending{};
  bool asrMode{};
  RECT hitRegion{};
  bool hitRegionApplied{};

  void initializeDevice(HWND target, bool duplicateDesktop = true) {
    ComPtr<IDXGIFactory1> factory;
    HRESULT hr = CreateDXGIFactory1(IID_PPV_ARGS(&factory));
    if (FAILED(hr)) throw hresult_error(hr, L"CreateDXGIFactory1 failed");
    const HMONITOR targetMonitor = MonitorFromWindow(target, MONITOR_DEFAULTTONEAREST);
    bool matchingOutputFound = false;
    HRESULT deviceCreationError = S_OK;
    for (UINT index = 0; ; ++index) {
      ComPtr<IDXGIAdapter1> candidate;
      hr = factory->EnumAdapters1(index, &candidate);
      if (hr == DXGI_ERROR_NOT_FOUND) break;
      if (FAILED(hr)) throw hresult_error(hr, L"EnumAdapters1 failed");
      DXGI_ADAPTER_DESC1 desc{};
      candidate->GetDesc1(&desc);
      ComPtr<IDXGIOutput> matchedOutput;
      for (UINT outputIndex = 0; ; ++outputIndex) {
        ComPtr<IDXGIOutput> candidateOutput;
        HRESULT outputHr = candidate->EnumOutputs(outputIndex, &candidateOutput);
        if (outputHr == DXGI_ERROR_NOT_FOUND) break;
        if (FAILED(outputHr)) throw hresult_error(outputHr, L"Enumerate adapter outputs failed");
        DXGI_OUTPUT_DESC outputDesc{};
        if (SUCCEEDED(candidateOutput->GetDesc(&outputDesc))
            && outputDesc.AttachedToDesktop && outputDesc.Monitor == targetMonitor) {
          matchedOutput = candidateOutput;
          outputBounds = outputDesc.DesktopCoordinates;
          outputRotation = outputDesc.Rotation;
          matchingOutputFound = true;
          break;
        }
      }
      if (!matchedOutput) continue;
      D3D_FEATURE_LEVEL feature{};
      hr = D3D11CreateDevice(candidate.Get(), D3D_DRIVER_TYPE_UNKNOWN, nullptr,
          D3D11_CREATE_DEVICE_BGRA_SUPPORT, nullptr, 0, D3D11_SDK_VERSION,
          &device, &feature, &context);
      if (SUCCEEDED(hr)) { adapter = candidate; output = matchedOutput; break; }
      deviceCreationError = hr;
      device.Reset(); context.Reset();
    }
    if (!device || !adapter || !output) {
      if (!matchingOutputFound) throw hresult_error(E_NOINTERFACE, L"No attached DXGI output matches the foreground window monitor");
      throw hresult_error(FAILED(deviceCreationError) ? deviceCreationError : E_FAIL,
          L"The adapter owning the foreground monitor output could not create a D3D11 device");
    }
    // Diagnostic GPU scheduling priority (default off): apply right after
    // device creation and log requested/applied/readback. Scope=render defers
    // a rel/abs GPU token to per-render boost/restore and hands over the DXGI
    // device + baseline readback.
    GpuRenderPriorityState renderPriorityState;
    applyGpuPriority(device.Get(), &renderPriorityState);
    gpuPriorityDevice = std::move(renderPriorityState.dxgiDevice);
    gpuPriorityBaselineAvailable = renderPriorityState.baselineAvailable;
    gpuPriorityBaseline = renderPriorityState.baselinePriority;
    gpuPriorityBoosted = false;
    gpuPriorityWaitQuery.Reset();
    ComPtr<IDXGIDevice1> latencyDevice;
    if (duplicateDesktop && SUCCEEDED(device.As(&latencyDevice))) {
      const HRESULT latencyHr = latencyDevice->SetMaximumFrameLatency(1);
      if (FAILED(latencyHr)) warning("SetMaximumFrameLatency(1) failed (HRESULT " + std::to_string(static_cast<unsigned long>(latencyHr)) + ")");
    }
    if (duplicateDesktop) {
      ComPtr<IDXGIOutput1> output1;
      if (FAILED(hr = output.As(&output1))) throw hresult_error(hr, L"Query IDXGIOutput1 failed");
      if (FAILED(hr = output1->DuplicateOutput(device.Get(), &duplication)))
        throw hresult_error(hr, L"Create Desktop Duplication for the output failed");
    }
    DXGI_ADAPTER_DESC1 selectedAdapter{};
    DXGI_OUTPUT_DESC selectedOutput{};
    if (FAILED(hr = adapter->GetDesc1(&selectedAdapter))) throw hresult_error(hr, L"Read selected Intel adapter identity failed");
    if (FAILED(hr = output->GetDesc(&selectedOutput))) throw hresult_error(hr, L"Read selected Intel output identity failed");
    std::string outputName;
    for (const wchar_t character : selectedOutput.DeviceName) {
      if (character == L'\0') break;
      outputName.push_back(character >= 0 && character <= 0x7f ? static_cast<char>(character) : '?');
    }
    std::ostringstream outputInfo;
    outputInfo << "INFO Window capture render adapter=0x" << std::hex << selectedAdapter.VendorId << ":0x" << selectedAdapter.DeviceId
      << " output=" << outputName
      << " monitor=0x" << std::uppercase << reinterpret_cast<uintptr_t>(selectedOutput.Monitor);
    statusLine(outputInfo.str());

    ComPtr<ID3DBlob> vs, ps, resizePs, errors;
    hr = D3DCompile(kShader, sizeof(kShader)-1, "ArcPowerScreenSharpen", nullptr, nullptr,
        "VS", "vs_4_0", D3DCOMPILE_OPTIMIZATION_LEVEL3, 0, &vs, &errors);
    if (FAILED(hr)) throw hresult_error(hr, L"Compile vertex shader failed");
    hr = D3DCompile(kShader, sizeof(kShader)-1, "ArcPowerScreenSharpen", nullptr, nullptr,
        "PS", "ps_4_0", D3DCOMPILE_OPTIMIZATION_LEVEL3, 0, &ps, &errors);
    if (FAILED(hr)) throw hresult_error(hr, L"Compile pixel shader failed");
    hr = D3DCompile(kLanczosShader, sizeof(kLanczosShader)-1, "ArcPowerASR", nullptr, nullptr,
        "ResizePS", "ps_4_0", D3DCOMPILE_OPTIMIZATION_LEVEL3, 0, &resizePs, &errors);
    if (FAILED(hr)) throw hresult_error(hr, L"Compile Lanczos-3 pixel shader failed");
    if (FAILED(hr = device->CreateVertexShader(vs->GetBufferPointer(), vs->GetBufferSize(), nullptr, &vertexShader)))
      throw hresult_error(hr, L"CreateVertexShader failed");
    if (FAILED(hr = device->CreatePixelShader(ps->GetBufferPointer(), ps->GetBufferSize(), nullptr, &pixelShader)))
      throw hresult_error(hr, L"CreatePixelShader failed");
    if (FAILED(hr = device->CreatePixelShader(resizePs->GetBufferPointer(), resizePs->GetBufferSize(), nullptr, &lanczosPixelShader)))
      throw hresult_error(hr, L"Create Lanczos-3 pixel shader failed");

    wchar_t modulePath[MAX_PATH * 4]{};
    const DWORD moduleLength = GetModuleFileNameW(nullptr, modulePath, static_cast<DWORD>(std::size(modulePath)));
    if (!moduleLength || moduleLength >= std::size(modulePath)) throw hresult_error(HRESULT_FROM_WIN32(GetLastError()), L"Resolve FSR shader location failed");
    std::wstring fsrPath(modulePath, moduleLength);
    const size_t separator = fsrPath.find_last_of(L"\\/");
    if (separator == std::wstring::npos) throw hresult_error(E_INVALIDARG, L"Resolve FSR shader directory failed");
    fsrPath.resize(separator + 1);
    fsrPath += L"fsr1\\ArcPower.Fsr1.hlsl";
    ComPtr<ID3DBlob> easuCs, rcasCs, fsrVs, rcasPs;
    const UINT shaderFlags = D3DCOMPILE_OPTIMIZATION_LEVEL3 | D3DCOMPILE_ENABLE_STRICTNESS;
    hr = D3DCompileFromFile(fsrPath.c_str(), nullptr, D3D_COMPILE_STANDARD_FILE_INCLUDE, "EasuCS", "cs_5_0", shaderFlags, 0, &easuCs, &errors);
    if (FAILED(hr)) throw hresult_error(hr, L"Compile FSR EASU compute shader failed");
    hr = D3DCompileFromFile(fsrPath.c_str(), nullptr, D3D_COMPILE_STANDARD_FILE_INCLUDE, "RcasCS", "cs_5_0", shaderFlags, 0, &rcasCs, &errors);
    if (FAILED(hr)) throw hresult_error(hr, L"Compile FSR RCAS compute shader failed");
    hr = D3DCompileFromFile(fsrPath.c_str(), nullptr, D3D_COMPILE_STANDARD_FILE_INCLUDE, "VS", "vs_5_0", shaderFlags, 0, &fsrVs, &errors);
    if (FAILED(hr)) throw hresult_error(hr, L"Compile FSR vertex shader failed");
    hr = D3DCompileFromFile(fsrPath.c_str(), nullptr, D3D_COMPILE_STANDARD_FILE_INCLUDE, "RcasPS", "ps_5_0", shaderFlags, 0, &rcasPs, &errors);
    if (FAILED(hr)) throw hresult_error(hr, L"Compile FSR RCAS pixel shader failed");
    ComPtr<ID3DBlob> rcasDirectPs;
    hr = D3DCompileFromFile(fsrPath.c_str(), nullptr, D3D_COMPILE_STANDARD_FILE_INCLUDE, "RcasDirectPS", "ps_5_0", shaderFlags, 0, &rcasDirectPs, &errors);
    if (FAILED(hr)) throw hresult_error(hr, L"Compile FSR RCAS direct pixel shader failed");
    if (FAILED(hr = device->CreateComputeShader(easuCs->GetBufferPointer(), easuCs->GetBufferSize(), nullptr, &easuComputeShader)))
      throw hresult_error(hr, L"Create FSR EASU compute shader failed");
    if (FAILED(hr = device->CreateComputeShader(rcasCs->GetBufferPointer(), rcasCs->GetBufferSize(), nullptr, &rcasComputeShader)))
      throw hresult_error(hr, L"Create FSR RCAS compute shader failed");
    if (FAILED(hr = device->CreateVertexShader(fsrVs->GetBufferPointer(), fsrVs->GetBufferSize(), nullptr, &fsrVertexShader)))
      throw hresult_error(hr, L"Create FSR vertex shader failed");
    if (FAILED(hr = device->CreatePixelShader(rcasPs->GetBufferPointer(), rcasPs->GetBufferSize(), nullptr, &fsrRcasPixelShader)))
      throw hresult_error(hr, L"Create FSR RCAS pixel shader failed");
    if (FAILED(hr = device->CreatePixelShader(rcasDirectPs->GetBufferPointer(), rcasDirectPs->GetBufferSize(), nullptr, &fsrRcasDirectPixelShader)))
      throw hresult_error(hr, L"Create FSR RCAS direct pixel shader failed");
    D3D11_BUFFER_DESC cb{}; cb.ByteWidth = 96; cb.Usage = D3D11_USAGE_DEFAULT; cb.BindFlags = D3D11_BIND_CONSTANT_BUFFER;
    if (FAILED(hr = device->CreateBuffer(&cb, nullptr, &constants))) throw hresult_error(hr, L"CreateBuffer failed");
    D3D11_SAMPLER_DESC sm{}; sm.Filter = D3D11_FILTER_MIN_MAG_MIP_POINT;
    sm.AddressU = sm.AddressV = sm.AddressW = D3D11_TEXTURE_ADDRESS_CLAMP;
    if (FAILED(hr = device->CreateSamplerState(&sm, &sampler))) throw hresult_error(hr, L"CreateSamplerState failed");
    sm.Filter = D3D11_FILTER_MIN_MAG_MIP_LINEAR;
    if (FAILED(hr = device->CreateSamplerState(&sm, &fsrSampler))) throw hresult_error(hr, L"Create FSR sampler failed");
    D3D11_RASTERIZER_DESC rs{}; rs.FillMode = D3D11_FILL_SOLID; rs.CullMode = D3D11_CULL_NONE; rs.DepthClipEnable = TRUE;
    if (FAILED(hr = device->CreateRasterizerState(&rs, &rasterizer))) throw hresult_error(hr, L"CreateRasterizerState failed");
  }

  void resetGraphics() noexcept {
    // Dropping the device/back buffer discards any admitted frame that was not
    // presented. Count it before the state that proves it is gone.
    discardPendingFrame();
    resetTickOverlayState();
    // Force-clear the early-release ring before the context/device are dropped:
    // an unfinished copy cannot complete after reset, and stale inUse slots
    // would permanently wedge the ring on recovery. All queries are reset.
    clearWgcReleaseRing(true);
    stagedDirectSlot = -1;
    for (auto& slot : wgcReleaseRing) {
      slot.query.Reset(); slot.srv.Reset(); slot.frame.close();
      slot.inUse = false; slot.submitted = false;
    }
    // Render-scoped GPU priority must never remain raised across teardown or
    // device recreation; restore the init baseline before dropping the device.
    try {
      if (gpuPriorityBoosted) restoreRenderPriority();
    } catch (...) {}
    gpuPriorityBoosted = false;
    gpuPriorityWaitQuery.Reset();
    gpuPriorityDevice.Reset();
    gpuPriorityBaselineAvailable = false;
    gpuPriorityBaseline = 0;
    cropSrv.Reset(); cropTexture.Reset(); cropFormat = DXGI_FORMAT_UNKNOWN; backBufferRtv.Reset();
    duplication.Reset(); output.Reset(); adapter.Reset();
    horizontalSrv.Reset(); horizontalRtv.Reset(); horizontalTexture.Reset(); scaledSrv.Reset(); scaledRtv.Reset(); scaledTexture.Reset();
    easuTargetUav.Reset(); easuTargetSrv.Reset(); easuTargetTexture.Reset();
    finalTargetUav.Reset(); finalTargetSrv.Reset(); finalTargetTexture.Reset();
    rcasSrv.Reset(); rcasRtv.Reset(); rcasTexture.Reset();
    fsrRcasPixelShader.Reset(); fsrRcasDirectPixelShader.Reset(); fsrVertexShader.Reset();
    fsrSampler.Reset(); sampler.Reset(); rasterizer.Reset(); constants.Reset(); rcasComputeShader.Reset(); easuComputeShader.Reset(); lanczosPixelShader.Reset(); pixelShader.Reset(); vertexShader.Reset();
    context.Reset(); device.Reset(); outputBounds = {}; outputRotation = DXGI_MODE_ROTATION_UNSPECIFIED;
    sourceBounds = {}; hasSourceBounds = false;
    sourceRefreshPending = presentationPending = false;
    clearPendingBookkeeping();
    stagedFrameTimestamp100ns = 0;
    lastPresentAttemptQpc = 0;
    hasRenderedContent = false;
  }

  bool updateSourceGeometry(const RECT& bounds) {
    if (hasSourceBounds && rectEqual(sourceBounds, bounds)) return false;
    sourceBounds = bounds; hasSourceBounds = true;
    sourceRefreshPending = true;
    presentationPending = false;
    tickStaged = false;
    tickHasRenderedFrame = false;
    tickRenderSubmitted = false;
    tickRenderComplete = false;
    clearPendingBookkeeping();
    cropSrv.Reset(); cropTexture.Reset(); cropFormat = DXGI_FORMAT_UNKNOWN;
    sourceWidth = sourceHeight = 0;
    horizontalSrv.Reset(); horizontalRtv.Reset(); horizontalTexture.Reset();
    scaledSrv.Reset(); scaledRtv.Reset(); scaledTexture.Reset();
    easuTargetUav.Reset(); easuTargetSrv.Reset(); easuTargetTexture.Reset();
    finalTargetUav.Reset(); finalTargetSrv.Reset(); finalTargetTexture.Reset();
    rcasSrv.Reset(); rcasRtv.Reset(); rcasTexture.Reset();
    return true;
  }

  void copyCapturedWindowFrame(ID3D11Texture2D* frame, UINT sourceX, UINT sourceY, UINT frameWidth, UINT frameHeight) {
    if (!device || !frame || !frameWidth || !frameHeight) throw hresult_error(E_INVALIDARG, L"Invalid captured window frame");
    D3D11_TEXTURE2D_DESC sourceDesc{}; frame->GetDesc(&sourceDesc);
    if (sourceDesc.Format != DXGI_FORMAT_B8G8R8A8_UNORM || sourceX > sourceDesc.Width || sourceY > sourceDesc.Height
        || frameWidth > sourceDesc.Width - sourceX || frameHeight > sourceDesc.Height - sourceY)
      throw hresult_error(E_INVALIDARG, L"Captured window format or dimensions are unsupported");
    if (!cropTexture || sourceWidth != frameWidth || sourceHeight != frameHeight || cropFormat != sourceDesc.Format) {
      cropSrv.Reset(); cropTexture.Reset();
      D3D11_TEXTURE2D_DESC desc{}; desc.Width = frameWidth; desc.Height = frameHeight;
      desc.MipLevels = 1; desc.ArraySize = 1; desc.Format = sourceDesc.Format;
      desc.SampleDesc.Count = 1; desc.Usage = D3D11_USAGE_DEFAULT; desc.BindFlags = D3D11_BIND_SHADER_RESOURCE;
      HRESULT hr = device->CreateTexture2D(&desc, nullptr, &cropTexture);
      if (FAILED(hr)) throw hresult_error(hr, L"Create captured window texture failed");
      D3D11_SHADER_RESOURCE_VIEW_DESC view{}; view.Format = sourceDesc.Format;
      view.ViewDimension = D3D11_SRV_DIMENSION_TEXTURE2D; view.Texture2D.MipLevels = 1;
      if (FAILED(hr = device->CreateShaderResourceView(cropTexture.Get(), &view, &cropSrv)))
        throw hresult_error(hr, L"Create captured window shader resource failed");
      sourceWidth = frameWidth; sourceHeight = frameHeight; cropFormat = sourceDesc.Format;
    }
    D3D11_BOX box{sourceX, sourceY, 0, sourceX + frameWidth, sourceY + frameHeight, 1};
    context->CopySubresourceRegion(cropTexture.Get(), 0, 0, 0, 0, frame, 0, &box);
  }

  bool hasFreeWgcReleaseSlot() const {
    for (const auto& slot : wgcReleaseRing) if (!slot.inUse) return true;
    return false;
  }

  bool hasPendingWgcRelease() const {
    for (const auto& slot : wgcReleaseRing) if (slot.inUse) return true;
    return false;
  }

  unsigned wgcReleaseInUseCount() const {
    unsigned count = 0;
    for (const auto& slot : wgcReleaseRing) if (slot.inUse) ++count;
    return count;
  }

  void releaseWgcSlot(WgcReleaseSlot& slot) noexcept {
    if (stagedDirectSlot >= 0 && stagedDirectSlot < static_cast<int>(kWgcReleaseSlots)
        && &slot == &wgcReleaseRing[stagedDirectSlot]) stagedDirectSlot = -1;
    slot.srv.Reset();
    slot.submitted = false;
    if (!slot.inUse) return;
    slot.frame.close();
    ++wgcFramesReleased;
    slot.inUse = false;
  }

  bool hasStagedDirect() const {
    if (stagedDirectSlot < 0 || stagedDirectSlot >= static_cast<int>(kWgcReleaseSlots)) return false;
    const WgcReleaseSlot& slot = wgcReleaseRing[stagedDirectSlot];
    return slot.inUse && !slot.submitted && slot.frame.valid() && slot.srv;
  }

  bool releaseStagedDirect() noexcept {
    if (stagedDirectSlot < 0 || stagedDirectSlot >= static_cast<int>(kWgcReleaseSlots)) {
      stagedDirectSlot = -1;
      return false;
    }
    const int index = stagedDirectSlot;
    stagedDirectSlot = -1;
    WgcReleaseSlot& slot = wgcReleaseRing[index];
    if (slot.inUse && !slot.submitted) {
      releaseWgcSlot(slot);
      return true;
    }
    return false;
  }

  // End the direct-sample release query after the RCAS draw and flush before
  // Present. The WGC frame stays held until this query completes and
  // pollWgcReleases observes it, exactly like the copy path's copy query.
  bool completeStagedDirectRender() {
    if (!device || !context) return false;
    if (stagedDirectSlot < 0 || stagedDirectSlot >= static_cast<int>(kWgcReleaseSlots)) {
      stagedDirectSlot = -1;
      return false;
    }
    WgcReleaseSlot& slot = wgcReleaseRing[stagedDirectSlot];
    if (!slot.inUse || slot.submitted) { stagedDirectSlot = -1; return false; }
    if (!slot.query) {
      D3D11_QUERY_DESC desc{}; desc.Query = D3D11_QUERY_EVENT; desc.MiscFlags = 0;
      const HRESULT hr = device->CreateQuery(&desc, &slot.query);
      if (FAILED(hr)) throw hresult_error(hr, L"Create WGC direct render release query failed");
    }
    context->End(slot.query.Get());
    slot.submitted = true;
    stagedDirectSlot = -1;
    context->Flush();
    return true;
  }

  // Fallback for an already-staged direct capture that cannot be drawn
  // directly (e.g. crop/input dimension mismatch or a route change): copy it
  // into cropTexture through the existing copy path and hand its query to the
  // ring. Returns false without throwing if the copy is invalid.
  bool materializeStagedDirectToCopy(UINT inputWidth, UINT inputHeight) noexcept {
    if (!device || !context) { releaseStagedDirect(); return false; }
    if (stagedDirectSlot < 0 || stagedDirectSlot >= static_cast<int>(kWgcReleaseSlots)) return false;
    WgcReleaseSlot& slot = wgcReleaseRing[stagedDirectSlot];
    if (!slot.inUse || slot.submitted || !slot.frame.valid()
        || directCropWidth != inputWidth || directCropHeight != inputHeight) {
      releaseStagedDirect();
      return false;
    }
    try {
      copyCapturedWindowFrame(slot.frame.texture.Get(), directCropX, directCropY, directCropWidth, directCropHeight);
      if (!slot.query) {
        D3D11_QUERY_DESC desc{}; desc.Query = D3D11_QUERY_EVENT; desc.MiscFlags = 0;
        const HRESULT hr = device->CreateQuery(&desc, &slot.query);
        if (FAILED(hr)) throw hresult_error(hr, L"Create WGC direct fallback copy query failed");
      }
      context->End(slot.query.Get());
      slot.srv.Reset();
      slot.submitted = true;
      stagedDirectSlot = -1;
      context->Flush();
      return true;
    } catch (...) {
      releaseStagedDirect();
      return false;
    }
  }

  void resetWgcSlot(WgcReleaseSlot& slot) noexcept {
    releaseWgcSlot(slot);
    slot.query.Reset();
  }

  // Poll the 2-slot early-release ring. stageCapturedFrame flushes immediately
  // after End(query), so a copy query completes and frees its slot without any
  // Present. A failed GetData (device lost/stale query) is a dead slot and is
  // cleared, never retried forever.
  void pollWgcReleases() {
    if (!context) {
      for (auto& slot : wgcReleaseRing) resetWgcSlot(slot);
      return;
    }
    for (auto& slot : wgcReleaseRing) {
      if (!slot.inUse) continue;
      // A staged direct frame has no GPU work reading it yet; only its render
      // may submit the query. Never release it from the poll.
      if (!slot.submitted) continue;
      if (probeStallWgcRelease) continue;
      if (!slot.query) { releaseWgcSlot(slot); continue; }
      BOOL done = FALSE;
      const HRESULT hr = context->GetData(slot.query.Get(), &done, sizeof(done), D3D11_ASYNC_GETDATA_DONOTFLUSH);
      if (FAILED(hr)) {
        slot.query.Reset();
        releaseWgcSlot(slot);
      } else if (done) {
        releaseWgcSlot(slot);
      }
    }
  }

  bool waitForWgcReleaseSlot(DWORD timeoutMs) {
    pollWgcReleases();
    if (hasFreeWgcReleaseSlot()) return true;
    if (!context) return false;
    const auto deadline = std::chrono::steady_clock::now() + std::chrono::milliseconds(timeoutMs);
    for (;;) {
      context->Flush();
      for (auto& slot : wgcReleaseRing) {
        if (!slot.inUse) continue;
        if (!slot.submitted) continue;
        if (probeStallWgcRelease) continue;
        if (!slot.query) { releaseWgcSlot(slot); continue; }
        BOOL done = FALSE;
        const HRESULT hr = context->GetData(slot.query.Get(), &done, sizeof(done), 0);
        if (FAILED(hr)) {
          slot.query.Reset();
          releaseWgcSlot(slot);
        } else if (done) {
          releaseWgcSlot(slot);
        }
      }
      if (hasFreeWgcReleaseSlot()) return true;
      if (std::chrono::steady_clock::now() >= deadline) return false;
      std::this_thread::yield();
    }
  }

  // Product WGC path: copy the frame into cropTexture, save its timestamp and
  // hand the WGC frame to the release ring. Flush immediately after End(query)
  // so the copy query finishes without depending on a later Present (otherwise
  // the 2-slot ring plus the 2-frame WGC pool stalls capture on Present rate).
  // The frame is closed later, only after the release query completes.
  //
  // --direct-sample (DirectRcasPs only): instead of copying into cropTexture,
  // keep the WGC frame in a ring slot as the staged direct source. Its SRV is
  // bound directly by the RCAS draw and its event query is ended after that
  // draw, so the frame is still released only after GPU work overlaps it. Any
  // direct setup failure warns once and falls back to the copy path above.
  bool stageCapturedFrame(WindowCapture::Frame&& frame, UINT sourceX, UINT sourceY,
      UINT frameWidth, UINT frameHeight, bool directRcasPath = false) {
    if (!device || !context || !frame.valid() || !frameWidth || !frameHeight) return false;
    if (directRcasPath && g_directSample) {
      // A newer capture replaces an unrendered staged frame: no GPU work has
      // read it yet, so closing it now is safe and matches latest-wins.
      if (stagedDirectSlot >= 0) releaseStagedDirect();
      D3D11_TEXTURE2D_DESC sourceDesc{};
      frame.texture->GetDesc(&sourceDesc);
      if (directCropValid(sourceDesc, sourceX, sourceY, frameWidth, frameHeight)) {
        if (!hasFreeWgcReleaseSlot() && !waitForWgcReleaseSlot(2)) {
          ++wgcReleaseTimeouts;
          frame.close();
          return false;
        }
        D3D11_SHADER_RESOURCE_VIEW_DESC view{};
        view.Format = sourceDesc.Format;
        view.ViewDimension = D3D11_SRV_DIMENSION_TEXTURE2D;
        view.Texture2D.MipLevels = 1;
        ComPtr<ID3D11ShaderResourceView> srv;
        const HRESULT srvHr = device->CreateShaderResourceView(frame.texture.Get(), &view, &srv);
        if (SUCCEEDED(srvHr) && srv) {
          WgcReleaseSlot* target = nullptr;
          for (auto& slot : wgcReleaseRing) {
            if (!slot.inUse) { target = &slot; break; }
          }
          if (!target) { frame.close(); return false; }
          const long long timestamp = frame.timestamp100ns;
          target->frame = std::move(frame);
          target->srv = std::move(srv);
          target->inUse = true;
          target->submitted = false;
          stagedDirectSlot = static_cast<int>(target - wgcReleaseRing);
          directCropX = sourceX; directCropY = sourceY;
          directCropWidth = frameWidth; directCropHeight = frameHeight;
          // Mirror copyCapturedWindowFrame's source-geometry bookkeeping so
          // routes that read sourceWidth/sourceHeight (probe tick) see the
          // staged crop size; no crop texture exists on the direct path.
          sourceWidth = frameWidth; sourceHeight = frameHeight;
          stagedFrameTimestamp100ns = timestamp;
          const unsigned held = wgcReleaseInUseCount();
          if (held > maxRingHeld) maxRingHeld = held;
          return true;
        }
        ++directSampleFallbacks;
        if (!directSampleFallbackReported) {
          directSampleFallbackReported = true;
          warning("DIRECT_SAMPLE unavailable (capture SRV creation failed, HRESULT " + formatHex(srvHr)
              + "); falling back to the copy path");
        }
        // Fall through to the existing copy path for this frame.
      } else {
        ++directSampleFallbacks;
        if (!directSampleFallbackReported) {
          directSampleFallbackReported = true;
          warning("DIRECT_SAMPLE crop/frame mismatch; falling back to the copy path");
        }
        // Fall through: copyCapturedWindowFrame validates and throws as before.
      }
    }
    if (stagedDirectSlot >= 0) releaseStagedDirect();
    if (!hasFreeWgcReleaseSlot() && !waitForWgcReleaseSlot(2)) {
      ++wgcReleaseTimeouts;
      // Bounded wait timed out with both prior frames still pending. Never
      // close one of those frames early and never overwrite their crop copy;
      // release only this not-yet-copied candidate and retry next iteration.
      frame.close();
      return false;
    }
    copyCapturedWindowFrame(frame.texture.Get(), sourceX, sourceY, frameWidth, frameHeight);
    stagedFrameTimestamp100ns = frame.timestamp100ns;
    WgcReleaseSlot* target = nullptr;
    for (auto& slot : wgcReleaseRing) {
      if (!slot.inUse) { target = &slot; break; }
    }
    if (!target) { frame.close(); return false; }
    if (!target->query) {
      D3D11_QUERY_DESC desc{}; desc.Query = D3D11_QUERY_EVENT; desc.MiscFlags = 0;
      const HRESULT hr = device->CreateQuery(&desc, &target->query);
      if (FAILED(hr)) throw hresult_error(hr, L"Create WGC copy release query failed");
    }
    // The event query is ended after CopySubresourceRegion, so it completes
    // only once the GPU copy out of the WGC frame has finished.
    context->End(target->query.Get());
    // Flush so the copy/query completes independently of Present. Without this
    // the WGC pool (capacity 3, ring 2) cannot deliver new frames while both
    // ring slots wait on a Present that may not happen under backpressure.
    context->Flush();
    target->srv.Reset();
    target->frame = std::move(frame);
    target->inUse = true;
    target->submitted = true;
    const unsigned held = wgcReleaseInUseCount();
    if (held > maxRingHeld) maxRingHeld = held;
    return true;
  }

  // Clear the ring on teardown after each copy query completes. forceReset is
  // used by resetGraphics before the context/device are discarded: after the
  // bounded wait any unfinished copy can no longer complete, so the slot must
  // be force-closed and every query reset; otherwise stale inUse slots with
  // dead queries permanently wedge the ring after recovery.
  void clearWgcReleaseRing(bool forceReset = false) noexcept {
    for (auto& slot : wgcReleaseRing) {
      if (!slot.inUse) {
        slot.srv.Reset();
        slot.submitted = false;
        if (forceReset) slot.query.Reset();
        continue;
      }
      // A staged direct frame has no submitted GPU work: closing it is safe
      // even when the release-query stall hook is active.
      if (!slot.submitted) {
        releaseWgcSlot(slot);
        if (forceReset) slot.query.Reset();
        continue;
      }
      if (probeStallWgcRelease) {
        ++wgcReleaseTimeouts;
        if (forceReset) {
          releaseWgcSlot(slot);
          slot.query.Reset();
        }
        continue;
      }
      bool closed = false;
      if (!slot.query) {
        closed = true;
      } else if (context) {
        context->Flush();
        BOOL done = FALSE;
        const auto deadline = std::chrono::steady_clock::now() + std::chrono::milliseconds(100);
        for (;;) {
          const HRESULT hr = context->GetData(slot.query.Get(), &done, sizeof(done), 0);
          if ((SUCCEEDED(hr) && done) || FAILED(hr)) { closed = true; break; }
          if (std::chrono::steady_clock::now() >= deadline) {
            ++wgcReleaseTimeouts;
            break;
          }
          std::this_thread::yield();
        }
      } else {
        closed = true;
      }
      if (!closed && forceReset) {
        // Reset is discarding the context/device: an unfinished copy cannot
        // complete, so force-clear the slot.
        closed = true;
      }
      if (closed) {
        releaseWgcSlot(slot);
        if (forceReset) slot.query.Reset();
      }
    }
  }

  void ensureComputeTarget(ComPtr<ID3D11Texture2D>& texture, ComPtr<ID3D11ShaderResourceView>& srv,
      ComPtr<ID3D11UnorderedAccessView>& uav, UINT targetWidth, UINT targetHeight) {
    D3D11_TEXTURE2D_DESC current{};
    if (texture) texture->GetDesc(&current);
    if (texture && srv && uav && current.Width == targetWidth && current.Height == targetHeight
        && current.Format == DXGI_FORMAT_R16G16B16A16_FLOAT) return;
    uav.Reset(); srv.Reset(); texture.Reset();
    D3D11_TEXTURE2D_DESC desc{}; desc.Width = targetWidth; desc.Height = targetHeight;
    desc.MipLevels = 1; desc.ArraySize = 1; desc.Format = DXGI_FORMAT_R16G16B16A16_FLOAT;
    desc.SampleDesc.Count = 1; desc.Usage = D3D11_USAGE_DEFAULT;
    desc.BindFlags = D3D11_BIND_SHADER_RESOURCE | D3D11_BIND_UNORDERED_ACCESS;
    HRESULT hr = device->CreateTexture2D(&desc, nullptr, &texture);
    if (FAILED(hr)) throw hresult_error(hr, L"Create FSR compute target texture failed");
    if (FAILED(hr = device->CreateShaderResourceView(texture.Get(), nullptr, &srv)))
      throw hresult_error(hr, L"Create FSR compute target shader resource failed");
    if (FAILED(hr = device->CreateUnorderedAccessView(texture.Get(), nullptr, &uav)))
      throw hresult_error(hr, L"Create FSR compute target unordered access view failed");
  }

  // WGC entry point: stage the captured window surface into cropTexture, then
  // run the FSR1/sharpen passes on it.
  bool renderCapturedWindow(ID3D11Texture2D* frame, UINT sourceX, UINT sourceY, UINT inputWidth, UINT inputHeight, bool upscale, int sharpness) {
    if (!swapChain || !overlay || !backBufferRtv || !frame || !inputWidth || !inputHeight || sharpness < 0 || sharpness > 100)
      return false;
    copyCapturedWindowFrame(frame, sourceX, sourceY, inputWidth, inputHeight);
    return renderPreparedFrame(inputWidth, inputHeight, upscale, sharpness);
  }

  // Render-scoped GPU priority helpers (--gpu-priority-scope=render).
  bool gpuRenderPriorityToggleRequested() const {
    return g_gpuPriorityScope == GpuPriorityScope::Render && !g_gpuPriorityChoice.spec.off()
        && (g_gpuPriorityChoice.spec.relative || g_gpuPriorityChoice.spec.absolute);
  }

  bool boostRenderPriority() {
    if (!gpuRenderPriorityToggleRequested() || !gpuPriorityDevice) return false;
    if (gpuPriorityBoosted) return true;
    const INT target = encodedGpuThreadPriority(g_gpuPriorityChoice.spec);
    const HRESULT hr = gpuPriorityDevice->SetGPUThreadPriority(target);
    if (FAILED(hr)) {
      ++gpuPriorityBoostFailures;
      static std::atomic<bool> boostWarningLogged{false};
      if (!boostWarningLogged.exchange(true)) {
        warning("GPU_PRIORITY renderScope SetGPUThreadPriority(" + std::to_string(target) + ") hr="
            + formatHex(hr) + "; render continues at baseline GPU priority");
      }
      return false;
    }
    gpuPriorityBoosted = true;
    ++gpuPriorityBoosts;
    return true;
  }

  // End the render-completion event query after the draw and flush, then wait
  // at most kGpuPriorityRenderWaitMs while boosted so the GPU executes the
  // render at high priority. A timeout/failure resets the query and returns
  // non-ready; the caller still restores and proceeds safely.
  GpuPriorityWaitOutcome waitRenderPriorityQuery() {
    if (!device || !context) return GpuPriorityWaitOutcome::Failed;
    if (!gpuPriorityWaitQuery) {
      D3D11_QUERY_DESC desc{}; desc.Query = D3D11_QUERY_EVENT; desc.MiscFlags = 0;
      const HRESULT hr = device->CreateQuery(&desc, &gpuPriorityWaitQuery);
      if (FAILED(hr)) { gpuPriorityWaitQuery.Reset(); return GpuPriorityWaitOutcome::Failed; }
    }
    context->End(gpuPriorityWaitQuery.Get());
    context->Flush();
    const auto deadline = std::chrono::steady_clock::now() + std::chrono::milliseconds(kGpuPriorityRenderWaitMs);
    for (;;) {
      BOOL done = FALSE;
      const HRESULT hr = context->GetData(gpuPriorityWaitQuery.Get(), &done, sizeof(done), 0);
      if (FAILED(hr)) { gpuPriorityWaitQuery.Reset(); return GpuPriorityWaitOutcome::Failed; }
      if (done) return GpuPriorityWaitOutcome::Ready;
      if (std::chrono::steady_clock::now() >= deadline) {
        gpuPriorityWaitQuery.Reset();
        return GpuPriorityWaitOutcome::Timeout;
      }
      std::this_thread::yield();
    }
  }

  void noteRenderPriorityWait(GpuPriorityWaitOutcome outcome) {
    if (outcome == GpuPriorityWaitOutcome::Ready) return;
    ++gpuPriorityRenderTimeouts;
    static std::atomic<bool> waitWarningLogged{false};
    if (!waitWarningLogged.exchange(true)) {
      warning(std::string("GPU_PRIORITY renderScope render wait ")
          + (outcome == GpuPriorityWaitOutcome::Timeout ? "timeout" : "failed")
          + " after " + std::to_string(kGpuPriorityRenderWaitMs)
          + "ms; restoring GPU priority and continuing");
    }
  }

  // Restore the init baseline (0/normal when no readback was available) and
  // log failures once; never fatal and never leaves a stale boosted flag.
  void restoreRenderPriority() {
    if (!gpuPriorityBoosted) return;
    gpuPriorityBoosted = false;
    const INT restore = gpuPriorityBaselineAvailable ? gpuPriorityBaseline : 0;
    HRESULT hr = E_NOINTERFACE;
    if (gpuPriorityDevice) hr = gpuPriorityDevice->SetGPUThreadPriority(restore);
    if (FAILED(hr)) {
      ++gpuPriorityRestoreFailures;
      static std::atomic<bool> restoreWarningLogged{false};
      if (!restoreWarningLogged.exchange(true)) {
        warning("GPU_PRIORITY renderScope restore SetGPUThreadPriority(" + std::to_string(restore) + ") hr="
            + formatHex(hr) + "; GPU priority may remain raised");
      }
      return;
    }
    ++gpuPriorityRestores;
  }

  // RAII around one renderPreparedFrame submission: boost before the first GPU
  // command, wait+restore before Present (or tick return), and restore on any
  // exception path without waiting.
  struct RenderPriorityGuard {
    Runtime* owner{};
    bool active{};
    bool finished{};
    explicit RenderPriorityGuard(Runtime* runtime) : owner(runtime) {}
    RenderPriorityGuard(const RenderPriorityGuard&) = delete;
    RenderPriorityGuard& operator=(const RenderPriorityGuard&) = delete;
    void boost() { if (owner) active = owner->boostRenderPriority(); }
    void waitAndRestore() {
      if (finished) return;
      finished = true;
      if (!active || !owner) return;
      const GpuPriorityWaitOutcome outcome = owner->waitRenderPriorityQuery();
      const GpuRenderPriorityAfterWait after = gpuRenderPriorityAfterWait(true, outcome);
      if (after.countTimeout) owner->noteRenderPriorityWait(outcome);
      if (after.restoreRequired) owner->restoreRenderPriority();
      active = false;
    }
    ~RenderPriorityGuard() {
      if (!finished && active && owner) {
        finished = true;
        owner->restoreRenderPriority();
        active = false;
      }
    }
  };

  // Renderer entry point shared by both capture routes. cropTexture already
  // holds the source image: WGC stages a window frame into it, DDA fills it
  // from the duplicated desktop, so neither route owns the shader path.
  bool renderPreparedFrame(UINT inputWidth, UINT inputHeight, bool upscale, int sharpness, bool presentNow = true) {
    if (!swapChain || !overlay || !backBufferRtv || !inputWidth || !inputHeight
        || sharpness < 0 || sharpness > 100)
      return false;
    const FsrPassPlan plan = fsrPassPlan(upscale, sharpness);
    const FsrRenderPath renderPath = fsrRenderPath(upscale, sharpness);
    // Direct sample: a staged WGC frame can be bound straight to the RCAS PS
    // when this render is the AIS-only DirectRcasPs path. Otherwise materialize
    // it into cropTexture through the copy path so the same frame still renders
    // through the route that asked for it, or fail safely.
    bool directReady = false;
    int directSlotIndex = -1;
    if (stagedDirectSlot >= 0) {
      const bool matchesPath = directSampleEligible(upscale, sharpness);
      if (matchesPath && hasStagedDirect() && directCropWidth == inputWidth && directCropHeight == inputHeight) {
        directReady = true;
        directSlotIndex = stagedDirectSlot;
      } else {
        if (matchesPath && !directSampleFallbackReported) {
          directSampleFallbackReported = true;
          warning("DIRECT_SAMPLE staged capture does not match the render geometry; falling back to the copy path");
        }
        // If the staged capture cannot be materialized, fail this render rather
        // than drawing a stale cropTexture from an earlier frame.
        if (!materializeStagedDirectToCopy(inputWidth, inputHeight)) return false;
      }
    }
    if (!directReady && (!cropTexture || !cropSrv)) return false;
    // Resolve target/back-buffer prerequisites before consuming the one-shot
    // pendingReplacement marker; a failure here must not swallow the marker.
    if (!selectBackBufferTarget()) return false;
    const UINT targetWidth = upscale ? static_cast<UINT>(viewport.right - viewport.left) : inputWidth;
    const UINT targetHeight = upscale ? static_cast<UINT>(viewport.bottom - viewport.top) : inputHeight;
    if (!targetWidth || !targetHeight) return false;
    // Render-scoped GPU priority: boost before the first render command. The
    // guard waits for the completion query and restores baseline priority
    // before Present/return, and restores on any exception path.
    RenderPriorityGuard priorityGuard(this);
    priorityGuard.boost();
    beginRenderedFrame();
    ++captureRenders;

    uint32_t params[24]{};
    if (plan.easu) buildFsrEasuConstants(params, inputWidth, inputHeight, targetWidth, targetHeight);
    if (plan.rcas) buildFsrRcasConstants(params, sharpness);

    // No-upscale sharpness 0 keeps the existing copy-only pixel shader path.
    if (renderPath == FsrRenderPath::Copy) {
      D3D11_VIEWPORT outputViewport{static_cast<float>(viewport.left), static_cast<float>(viewport.top),
          static_cast<float>(targetWidth), static_cast<float>(targetHeight), 0, 1};
      context->RSSetState(rasterizer.Get()); context->RSSetViewports(1, &outputViewport);
      context->OMSetRenderTargets(1, backBufferRtv.GetAddressOf(), nullptr);
      context->VSSetShader(vertexShader.Get(), nullptr, 0); context->PSSetShader(pixelShader.Get(), nullptr, 0);
      context->PSSetShaderResources(0, 1, cropSrv.GetAddressOf()); context->PSSetSamplers(0, 1, sampler.GetAddressOf());
      const float blitParams[24]{1.0f / targetWidth, 1.0f / targetHeight, 0, 0};
      context->UpdateSubresource(constants.Get(), 0, nullptr, blitParams, 0, 0);
      context->PSSetConstantBuffers(0, 1, constants.GetAddressOf());
      context->IASetInputLayout(nullptr); context->IASetPrimitiveTopology(D3D11_PRIMITIVE_TOPOLOGY_TRIANGLELIST);
      context->Draw(3, 0);
      ID3D11ShaderResourceView* nullView = nullptr; context->PSSetShaderResources(0, 1, &nullView);
      return finishPreparedRender(presentNow, &priorityGuard);
    }

    // AIS-only (AIS without ASR upscaling): one direct RCAS pixel-shader draw
    // straight to the BGRA back buffer. No RGBA16F target, no blit, no compute
    // dispatch. The direct path keeps the pre-Phase1B single-draw footprint.
    if (renderPath == FsrRenderPath::DirectRcasPs) {
      if (targetWidth != width || targetHeight != height) {
        const float black[4]{0, 0, 0, 1};
        context->ClearRenderTargetView(backBufferRtv.Get(), black);
      }
      D3D11_VIEWPORT outputViewport{0.0f, 0.0f, static_cast<float>(targetWidth), static_cast<float>(targetHeight), 0, 1};
      context->RSSetState(rasterizer.Get()); context->RSSetViewports(1, &outputViewport);
      context->OMSetRenderTargets(1, backBufferRtv.GetAddressOf(), nullptr);
      context->VSSetShader(fsrVertexShader.Get(), nullptr, 0);
      ID3D11ShaderResourceView* inputView = nullptr;
      if (directReady) {
        WgcReleaseSlot& directSlot = wgcReleaseRing[directSlotIndex];
        inputView = directSlot.srv.Get();
        context->PSSetShader(fsrRcasDirectPixelShader.Get(), nullptr, 0);
        // outputViewportOrigin = crop origin (.xy) and crop size (.zw); the
        // direct RCAS shader offsets loads into the WGC frame and returns zero
        // outside the crop, matching the pre-cropped copy path.
        params[20] = directCropX;
        params[21] = directCropY;
        params[22] = inputWidth;
        params[23] = inputHeight;
      } else {
        inputView = cropSrv.Get();
        context->PSSetShader(fsrRcasPixelShader.Get(), nullptr, 0);
      }
      context->PSSetShaderResources(0, 1, &inputView);
      context->PSSetSamplers(0, 1, fsrSampler.GetAddressOf());
      context->UpdateSubresource(constants.Get(), 0, nullptr, params, 0, 0);
      context->PSSetConstantBuffers(0, 1, constants.GetAddressOf());
      context->IASetInputLayout(nullptr); context->IASetPrimitiveTopology(D3D11_PRIMITIVE_TOPOLOGY_TRIANGLELIST);
      context->Draw(3, 0);
      ID3D11ShaderResourceView* nullView = nullptr; context->PSSetShaderResources(0, 1, &nullView);
      if (directReady && completeStagedDirectRender()) ++directSampleRenders;
      return finishPreparedRender(presentNow, &priorityGuard);
    }

    // Upscaling (EASU, with optional RCAS) keeps the RGBA16F compute + blit path.
    if (plan.easu && plan.rcas) {
      ensureComputeTarget(easuTargetTexture, easuTargetSrv, easuTargetUav, targetWidth, targetHeight);
    }
    ensureComputeTarget(finalTargetTexture, finalTargetSrv, finalTargetUav, targetWidth, targetHeight);
    context->UpdateSubresource(constants.Get(), 0, nullptr, params, 0, 0);
    context->CSSetConstantBuffers(0, 1, constants.GetAddressOf());
    context->CSSetSamplers(0, 1, fsrSampler.GetAddressOf());
    const UINT groupsX = (targetWidth + 15u) / 16u;
    const UINT groupsY = (targetHeight + 15u) / 16u;
    ID3D11UnorderedAccessView* nullUav = nullptr;
    ID3D11ShaderResourceView* nullView = nullptr;
    if (plan.easu) {
      ID3D11ShaderResourceView* inputView = cropSrv.Get();
      ID3D11UnorderedAccessView* outputView = plan.rcas ? easuTargetUav.Get() : finalTargetUav.Get();
      context->CSSetShader(easuComputeShader.Get(), nullptr, 0);
      context->CSSetShaderResources(0, 1, &inputView);
      context->CSSetUnorderedAccessViews(0, 1, &outputView, nullptr);
      context->Dispatch(groupsX, groupsY, 1);
      context->CSSetUnorderedAccessViews(0, 1, &nullUav, nullptr);
      context->CSSetShaderResources(0, 1, &nullView);
    }
    if (plan.rcas) {
      ID3D11ShaderResourceView* inputView = plan.easu ? easuTargetSrv.Get() : cropSrv.Get();
      ID3D11UnorderedAccessView* outputView = finalTargetUav.Get();
      context->CSSetShader(rcasComputeShader.Get(), nullptr, 0);
      context->CSSetShaderResources(0, 1, &inputView);
      context->CSSetUnorderedAccessViews(0, 1, &outputView, nullptr);
      context->Dispatch(groupsX, groupsY, 1);
      context->CSSetUnorderedAccessViews(0, 1, &nullUav, nullptr);
      context->CSSetShaderResources(0, 1, &nullView);
    }
    context->CSSetShader(nullptr, nullptr, 0);
    {
      ID3D11Buffer* nullBuffer = nullptr; context->CSSetConstantBuffers(0, 1, &nullBuffer);
      ID3D11SamplerState* nullSampler = nullptr; context->CSSetSamplers(0, 1, &nullSampler);
    }

    const UINT outputLeft = plan.easu ? static_cast<UINT>(viewport.left) : 0u;
    const UINT outputTop = plan.easu ? static_cast<UINT>(viewport.top) : 0u;
    if (outputLeft != 0 || outputTop != 0 || targetWidth != width || targetHeight != height) {
      const float black[4]{0, 0, 0, 1};
      context->ClearRenderTargetView(backBufferRtv.Get(), black);
    }
    D3D11_VIEWPORT outputViewport{static_cast<float>(outputLeft), static_cast<float>(outputTop),
        static_cast<float>(targetWidth), static_cast<float>(targetHeight), 0, 1};
    context->RSSetState(rasterizer.Get()); context->RSSetViewports(1, &outputViewport);
    context->OMSetRenderTargets(1, backBufferRtv.GetAddressOf(), nullptr);
    context->VSSetShader(vertexShader.Get(), nullptr, 0); context->PSSetShader(pixelShader.Get(), nullptr, 0);
    ID3D11ShaderResourceView* finalView = finalTargetSrv.Get();
    context->PSSetShaderResources(0, 1, &finalView); context->PSSetSamplers(0, 1, sampler.GetAddressOf());
    const float blitParams[24]{1.0f / targetWidth, 1.0f / targetHeight, 0, 0};
    context->UpdateSubresource(constants.Get(), 0, nullptr, blitParams, 0, 0);
    context->PSSetConstantBuffers(0, 1, constants.GetAddressOf());
    context->IASetInputLayout(nullptr); context->IASetPrimitiveTopology(D3D11_PRIMITIVE_TOPOLOGY_TRIANGLELIST);
    context->Draw(3, 0);
    context->PSSetShaderResources(0, 1, &nullView);
    return finishPreparedRender(presentNow, &priorityGuard);
  }

  bool usesMonitor(HWND target) const {
    if (!output || !target) return false;
    DXGI_OUTPUT_DESC desc{};
    return SUCCEEDED(output->GetDesc(&desc)) && desc.Monitor == MonitorFromWindow(target, MONITOR_DEFAULTTONEAREST) &&
        rectEqual(desc.DesktopCoordinates, outputBounds) && desc.Rotation == outputRotation;
  }

  HWND createOverlayWindow(const RECT& bounds, bool asr) {
    DWORD exStyle = WS_EX_TOPMOST | WS_EX_NOACTIVATE | WS_EX_TOOLWINDOW;
    if (flipPresenter()) {
      // A composed surface cannot hold a hardware plane. The flip presenter is
      // an unredirected HWND with no layered alpha and no window region.
      exStyle |= WS_EX_NOREDIRECTIONBITMAP;
    } else {
      exStyle |= WS_EX_LAYERED;
      if (!asr) exStyle |= WS_EX_TRANSPARENT;
    }
    HWND window = CreateWindowExW(exStyle,
        kOverlayClass, L"", WS_POPUP, bounds.left, bounds.top, static_cast<int>(width), static_cast<int>(height),
        nullptr, nullptr, GetModuleHandleW(nullptr), nullptr);
    if (!window) throw hresult_error(HRESULT_FROM_WIN32(GetLastError()), L"Create overlay window failed");
    if (!flipPresenter()) {
      // The legacy sharpener remains click-through through its layered alpha.
      // ASR owns pointer input and forwards mapped ordinary mouse messages to
      // the game without activation.
      if (!SetLayeredWindowAttributes(window, 0, 255, LWA_ALPHA))
        throw hresult_error(HRESULT_FROM_WIN32(GetLastError()), L"SetLayeredWindowAttributes failed");
    }
    if (probeAffinityEnabled) {
      if (!SetWindowDisplayAffinity(window, WDA_EXCLUDEFROMCAPTURE))
        throw hresult_error(HRESULT_FROM_WIN32(GetLastError()), L"SetWindowDisplayAffinity failed");
      DWORD affinity{};
      if (!GetWindowDisplayAffinity(window, &affinity) || affinity != WDA_EXCLUDEFROMCAPTURE)
        throw hresult_error(HRESULT_FROM_WIN32(GetLastError()), L"Overlay capture exclusion could not be verified");
    } else {
      // --probe-affinity=off: leave the surface capturable so an exclusion-only
      // cause of blocked plane promotion stays separable from the presenter.
      DWORD affinity{};
      const bool readable = GetWindowDisplayAffinity(window, &affinity) != FALSE;
      statusLine(std::string("INFO PROBE affinity=off exclusionApplied=false readback=")
          + (readable ? std::to_string(static_cast<unsigned long>(affinity)) : std::string("unreadable")));
    }
    return window;
  }

  // Returns S_OK when the flip presenter is ready. On failure the partially
  // created objects stay owned by the caller, which decides between the single
  // auto fallback and a fatal explicit-flip failure.
  HRESULT configureFlipSwapChain(const char*& reason) {
    reason = kPresenterReasonCreate;
    ComPtr<IDXGIDevice> dxgiDevice;
    HRESULT hr = device.As(&dxgiDevice);
    if (FAILED(hr)) return hr;
    ComPtr<IDXGIAdapter> baseAdapter;
    if (FAILED(hr = dxgiDevice->GetAdapter(&baseAdapter))) return hr;
    ComPtr<IDXGIFactory2> factory2;
    if (FAILED(hr = baseAdapter->GetParent(IID_PPV_ARGS(&factory2)))) return hr;
    DXGI_SWAP_CHAIN_DESC1 desc{};
    desc.Width = width; desc.Height = height; desc.Format = DXGI_FORMAT_B8G8R8A8_UNORM;
    desc.SampleDesc.Count = 1; desc.BufferUsage = DXGI_USAGE_RENDER_TARGET_OUTPUT;
    desc.BufferCount = 2; desc.Scaling = DXGI_SCALING_STRETCH;
    desc.SwapEffect = DXGI_SWAP_EFFECT_FLIP_DISCARD; desc.AlphaMode = DXGI_ALPHA_MODE_IGNORE;
    // No DXGI_SWAP_CHAIN_FLAG_ALLOW_TEARING: the helper is paced by capture
    // admission, never by tearing.
    desc.Flags = DXGI_SWAP_CHAIN_FLAG_FRAME_LATENCY_WAITABLE_OBJECT;
    ComPtr<IDXGISwapChain1> created;
    if (FAILED(hr = factory2->CreateSwapChainForHwnd(device.Get(), overlay, &desc, nullptr, nullptr, &created)))
      return hr;
    if (FAILED(hr = created.As(&flipSwapChain))) return hr;
    if (FAILED(hr = created.As(&swapChain))) return hr;
    ComPtr<IDXGISwapChain2> latencyChain;
    if (FAILED(hr = created.As(&latencyChain))) return hr;
    if (FAILED(hr = latencyChain->SetMaximumFrameLatency(2))) { reason = kPresenterReasonLatency; return hr; }
    UINT appliedLatency{};
    if (FAILED(hr = latencyChain->GetMaximumFrameLatency(&appliedLatency)) || appliedLatency != 2) {
      reason = kPresenterReasonLatency;
      return FAILED(hr) ? hr : E_FAIL;
    }
    frameLatencyHandle = latencyChain->GetFrameLatencyWaitableObject();
    if (!frameLatencyHandle) { reason = kPresenterReasonLatency; return E_HANDLE; }
    frameAdmitted = false;
    // Seed the target for the buffer the flip chain exposes right now; any
    // further buffer is acquired on first use by selectBackBufferTarget().
    flipTargets.clear();
    if (!selectBackBufferTarget()) { reason = kPresenterReasonTargets; return E_FAIL; }
    return S_OK;
  }

  void configureLegacySwapChain(bool pacedCapture) {
    DXGI_SWAP_CHAIN_DESC sd{}; sd.BufferCount = 2; sd.BufferDesc.Width = width; sd.BufferDesc.Height = height;
    sd.BufferDesc.Format = DXGI_FORMAT_B8G8R8A8_UNORM; sd.BufferUsage = DXGI_USAGE_RENDER_TARGET_OUTPUT;
    sd.OutputWindow = overlay; sd.SampleDesc.Count = 1; sd.Windowed = TRUE; sd.SwapEffect = DXGI_SWAP_EFFECT_DISCARD;
    ComPtr<IDXGIDevice> dxgiDevice;
    HRESULT hr = device.As(&dxgiDevice);
    if (FAILED(hr)) throw hresult_error(hr, L"Query IDXGIDevice failed");
    ComPtr<IDXGIAdapter> baseAdapter;
    if (FAILED(hr = dxgiDevice->GetAdapter(&baseAdapter))) throw hresult_error(hr, L"GetAdapter failed");
    ComPtr<IDXGIFactory> parentFactory;
    if (FAILED(hr = baseAdapter->GetParent(IID_PPV_ARGS(&parentFactory)))) throw hresult_error(hr, L"GetParent factory failed");
    if (pacedCapture) {
      // MPO reality: a composed/flip WGC swap chain cannot hold a hardware
      // plane. Under active MPO suppression the helper is DWM-composed and can
      // only reduce its own GPU work and Present footprint; no presenter flag
      // restores independent flip. Zero-second-composition sharpening is the
      // in-game/managed route and is outside this slice.
      //
      // Keep the layered HWND's existing hit-testing behavior. DirectComposition
      // explicitly supports layered targets, while its flip chain avoids the
      // legacy blt copy and exposes admission BEFORE touching the backbuffer.
      ComPtr<IDXGIFactory2> factory2;
      if (FAILED(hr = parentFactory.As(&factory2))) throw hresult_error(hr, L"Query capture swap-chain factory failed");
      DXGI_SWAP_CHAIN_DESC1 desc{};
      desc.Width = width; desc.Height = height; desc.Format = DXGI_FORMAT_B8G8R8A8_UNORM;
      desc.SampleDesc.Count = 1; desc.BufferUsage = DXGI_USAGE_RENDER_TARGET_OUTPUT;
      const UINT requestedBuffers = static_cast<UINT>(g_presentBuffers);
      desc.BufferCount = requestedBuffers; desc.Scaling = DXGI_SCALING_STRETCH;
      desc.SwapEffect = DXGI_SWAP_EFFECT_FLIP_SEQUENTIAL; desc.AlphaMode = DXGI_ALPHA_MODE_IGNORE;
      // The waitable flag is what makes SetMaximumFrameLatency pace admission.
      // A chain created without it reports a latency that never gates a slot.
      desc.Flags = DXGI_SWAP_CHAIN_FLAG_FRAME_LATENCY_WAITABLE_OBJECT;
      ComPtr<IDXGISwapChain1> captureSwapChain;
      if (FAILED(hr = factory2->CreateSwapChainForComposition(device.Get(), &desc, nullptr, &captureSwapChain)))
        throw hresult_error(hr, L"Create paced capture swap chain failed");
      // Read the buffer count back from the created chain: the diagnostic
      // --present-buffers value is reported only after this validation.
      DXGI_SWAP_CHAIN_DESC1 actualDesc{};
      if (FAILED(hr = captureSwapChain->GetDesc1(&actualDesc)) || actualDesc.BufferCount != requestedBuffers)
        throw hresult_error(FAILED(hr) ? hr : E_FAIL, L"Verify capture buffer count failed");
      presenterBuffers = static_cast<int>(actualDesc.BufferCount);
      if (FAILED(hr = captureSwapChain.As(&swapChain))) throw hresult_error(hr, L"Query capture swap chain failed");
      ComPtr<IDXGISwapChain2> pacedSwapChain;
      if (FAILED(hr = captureSwapChain.As(&pacedSwapChain))) throw hresult_error(hr, L"Query capture frame latency failed");
      const UINT requestedLatency = static_cast<UINT>(g_frameLatency);
      if (FAILED(hr = pacedSwapChain->SetMaximumFrameLatency(requestedLatency)))
        throw hresult_error(hr, L"Set capture frame latency failed");
      UINT appliedLatency{};
      if (FAILED(hr = pacedSwapChain->GetMaximumFrameLatency(&appliedLatency)) || appliedLatency != requestedLatency)
        throw hresult_error(FAILED(hr) ? hr : E_FAIL, L"Verify capture frame latency failed");
      presenterLatency = static_cast<int>(appliedLatency);
      presenterWaitable = true;
      frameLatencyHandle = pacedSwapChain->GetFrameLatencyWaitableObject();
      if (!frameLatencyHandle) throw hresult_error(E_HANDLE, L"Capture frame-latency handle is unavailable");
      frameAdmitted = false;
      if (FAILED(hr = DCompositionCreateDevice(dxgiDevice.Get(), IID_PPV_ARGS(&compositionDevice))))
        throw hresult_error(hr, L"Create capture composition device failed");
      if (FAILED(hr = compositionDevice->CreateTargetForHwnd(overlay, TRUE, &compositionTarget)))
        throw hresult_error(hr, L"Create capture composition target failed");
      if (FAILED(hr = compositionDevice->CreateVisual(&compositionVisual))) throw hresult_error(hr, L"Create capture visual failed");
      if (FAILED(hr = compositionVisual->SetContent(captureSwapChain.Get()))) throw hresult_error(hr, L"Set capture visual content failed");
      if (FAILED(hr = compositionTarget->SetRoot(compositionVisual.Get()))) throw hresult_error(hr, L"Set capture visual root failed");
      if (FAILED(hr = compositionDevice->Commit())) throw hresult_error(hr, L"Commit capture composition failed");
      statusLine("INFO CAPTURE_PRESENT flip-sequential waitable=true maximumFrameLatency="
          + std::to_string(presenterLatency) + " buffers=" + std::to_string(presenterBuffers));
    } else {
      // Unpaced legacy swap chain (Desktop Duplication route). The tuning
      // levers apply only to the paced WGC presenter, so no latency is
      // requested or claimed here.
      presenterLatency = 0;
      presenterWaitable = false;
      presenterBuffers = 0;
      if (FAILED(hr = parentFactory->CreateSwapChain(device.Get(), &sd, &swapChain)))
        throw hresult_error(hr, L"CreateSwapChain failed");
    }
    ComPtr<ID3D11Texture2D> backBuffer;
    if (FAILED(hr = swapChain->GetBuffer(0, IID_PPV_ARGS(&backBuffer)))) throw hresult_error(hr, L"GetBuffer failed");
    if (FAILED(hr = device->CreateRenderTargetView(backBuffer.Get(), nullptr, &backBufferRtv))) throw hresult_error(hr, L"CreateRenderTargetView failed");
  }

  void createOverlay(const RECT& bounds, HWND target, bool asr, bool pacedCapture = false) {
    if (bounds.right <= bounds.left || bounds.bottom <= bounds.top) throw hresult_error(E_INVALIDARG, L"Invalid DWM window bounds");
    if (!usesMonitor(target)) throw hresult_error(E_NOINTERFACE, L"Foreground window is not on the duplicated Intel output");
    width = static_cast<UINT>(bounds.right - bounds.left);
    height = static_cast<UINT>(bounds.bottom - bounds.top);
    lastTarget = target; lastBounds = bounds; lastAsr = asr; lastPaced = pacedCapture;
    wchar_t statsSetting[2]{};
    captureStatsEnabled = GetEnvironmentVariableW(L"ARC_POWER_CAPTURE_STATS", statsSetting, 2) == 1 && statsSetting[0] == L'1';
    if (captureStatsEnabled) { captureTimings.reserve(4096); captureSubmissionGaps.reserve(4096); }

    bool flipReady = false;
    const char* flipReason = kPresenterReasonCreate;
    HRESULT flipHr = S_OK;
    std::string legacyReason = presenterPreference == PresenterPreference::Auto
        ? kPresenterReasonAutoLegacy : kPresenterReasonRequested;
    HRESULT legacyHr = S_OK;
    if (presenterRequiresFlip(presenterPreference)) {
      presenterPath = PresenterPath::Flip;
      overlay = createOverlayWindow(bounds, asr);
      flipHr = configureFlipSwapChain(flipReason);
      if (SUCCEEDED(flipHr)) {
        flipReady = true;
      } else {
        // An explicit flip request is diagnostic-only and never degrades
        // silently: report it and fail this overlay creation.
        teardownPresenterObjects();
        const PresenterDecision decision = decidePresenter(PresenterPreference::Flip, flipHr, flipReason);
        error(std::string("PRESENTER path=flip-discard-hwnd reason=") + decision.reason + " hr=" + formatHex(flipHr));
        throw hresult_error(flipHr, L"Flip presenter creation failed");
      }
    }
    if (!flipReady) {
      presenterPath = PresenterPath::Legacy;
      overlay = createOverlayWindow(bounds, asr);
      configureLegacySwapChain(pacedCapture);
    }
    std::string presenterLine = presenterReportLine(presenterPath,
        flipReady ? "flip-discard-hwnd" : legacyReason.c_str(), flipReady ? S_OK : legacyHr, captureDecision);
    // Only the paced WGC legacy chain has a verified frame latency; the DDA
    // chain and the flip presenter are deliberately unchanged.
    if (!flipReady && pacedCapture) {
      // Reflect runtime clock fallback too (a WAIT_FAILED earlier in this run
      // keeps tickClockFailed set across overlay recreation), matching
      // INFO PRESENT_TICK and INFO CAPTURE_SUMMARY.
      presenterLine += presenterTuningSuffix(presenterLatency, presenterWaitable, g_newestOnly,
          g_presentCadence, presenterBuffers, g_presentMinTicks,
          tickClockName(), tickFallbackReason(), g_directSample);
    }
    statusLine(presenterLine);
    g_overlayHit.flipPresenter = flipPresenter();
    g_overlayHit.interactive = asr;
    g_overlayHit.region = RECT{0, 0, static_cast<LONG>(width), static_cast<LONG>(height)};
    overlayVisible = false;
    presenterPresents = 0;
    presenterStartQpc = 0;
    // A fresh overlay has no rendered image yet: a display tick must wait for
    // the first real frame instead of re-presenting an empty back buffer.
    hasRenderedContent = false;
    // Fresh overlay: reset per-overlay compositor tick / pending render state.
    resetTickOverlayState();
    // Start the periodic CAPTURE_SUMMARY window and report the compositor's
    // timing once for this overlay. Timing-array stats stay env-gated.
    captureSummaryActive = true;
    summaryStartQpc = qpc();
    emitCompositionInfo();
  }

  void showOverlay() {
    if (!overlay || overlayVisible) return;
    if (probeSuppressShow) {
      // capture-only cell: the output window is created and kept hidden, so it
      // can hold no plane and the compositor never sees it.
      ShowWindow(overlay, SW_HIDE);
      return;
    }
    if (!SetWindowPos(overlay, HWND_TOPMOST, 0, 0, 0, 0, SWP_NOMOVE | SWP_NOSIZE | SWP_NOACTIVATE | SWP_SHOWWINDOW))
      throw hresult_error(HRESULT_FROM_WIN32(GetLastError()), L"Show overlay without activation failed");
    overlayVisible = true;
  }

  void clearPendingBookkeeping() noexcept {
    pendingTimestamp100ns = 0;
    pendingSinceQpc = 0;
    pendingReplacement = false;
  }

  void notePresentSuccessful() {
    ++capturePresents; frameAdmitted = false; presentationPending = false;
    clearPendingBookkeeping();
    // An image has been accepted for display, so a display-cadence tick may
    // re-present it. Set by the accepted Present, never by a render attempt: a
    // rejected present still has its image pending, not on screen.
    hasRenderedContent = true;
    ++presenterPresents;
    if (presenterStartQpc == 0) presenterStartQpc = qpc();
    presenterDeviceLostAttempts = 0;
    if (captureStatsEnabled) {
      const auto now = qpc();
      if (lastSubmissionQpc && captureSubmissionGaps.size() < 4096)
        captureSubmissionGaps.push_back(qpcMs(now - lastSubmissionQpc));
      lastSubmissionQpc = now;
    }
  }

  // A frame that was admitted or rendered but never accepted by Present is a
  // discard. Count it explicitly and release its software admission so no
  // redraw can make an admitted image vanish silently.
  void discardPendingFrame() {
    if (!frameAdmitted && !presentationPending) return;
    ++presentPacing.abandoned;
    if (presentPacing.pendingDepth) --presentPacing.pendingDepth;
    frameAdmitted = false;
    presentationPending = false;
    clearPendingBookkeeping();
  }

  // Latest-wins replacement of the image while Present is still busy. The
  // admitted token and presentationPending flag are deliberately preserved:
  // this is one image slot, not a second admission, and it is not abandoned.
  void replacePendingFrame() {
    if (!presentationPending || !frameAdmitted) return;
    ++presentPacing.pendingReplaced;
    pendingReplacement = true;
  }

  // Stale pending image discarded after kPendingStaleMs. staleTimeouts counts
  // the timeout once; discardPendingFrame increments abandoned exactly once and
  // clears the flags, so a repeated call is a no-op.
  void discardStalePendingFrame() {
    if (!presentationPending && !frameAdmitted) return;
    ++presentPacing.staleTimeouts;
    discardPendingFrame();
  }

  // Called before a new render overwrites the back buffer. If the previous
  // rendered image was never accepted by Present, this redraw discards it,
  // except when a newer capture explicitly replaced the pending image: that
  // replacement keeps the admission and waits for the single new Present.
  void beginRenderedFrame() {
    if (pendingReplacement) { pendingReplacement = false; return; }
    if (presentationPending) discardPendingFrame();
  }

  bool presentOverlay() {
    lastPresentAttemptQpc = qpc();
    // Time only the DDA cadence probe; the product path keeps the original
    // call shape and makes no extra clock query.
    if (!ddaCadenceEnabled) return presentOverlayInner();
    const long long before = qpc();
    const bool presented = presentOverlayInner();
    ddaPresentTicks += qpc() - before;
    return presented;
  }

  bool presentOverlayInner() {
    if (!swapChain) return false;
    if (probeNoPresent) {
      // capture-only cell: the frame was admitted and rendered, then dropped
      // without a Present. The window exists but was never shown, so it cannot
      // hold a plane. This is a discard by construction; release the admission
      // so capture keeps running.
      discardPendingFrame();
      return true;
    }
    if (flipPresenter()) {
      // Blocking present: on a full queue this waits for the compositor instead
      // of returning WAS_STILL_DRAWING, so an admitted frame is never dropped.
      return completeFlipPresentation(swapChain->Present(0, 0));
    }
    return completePresentation(swapChain->Present(0, DXGI_PRESENT_DO_NOT_WAIT));
  }

  bool completePresentation(HRESULT hr) {
    const PresentApply outcome = applyPresentResult(hr, presentPacing);
    if (outcome == PresentApply::Presented) {
      if (hr == DXGI_STATUS_OCCLUDED) {
        // Legacy semantics: an occluded present displayed nothing, so it is
        // counted separately and retried rather than counted as a present.
        frameAdmitted = false; presentationPending = false;
        clearPendingBookkeeping();
        return false;
      }
      if (frameLatencyHandle) notePresentSuccessful();
      return true;
    }
    if (hr == DXGI_ERROR_WAS_STILL_DRAWING) {
      // Deferred, not failed: keep the admission and re-present this image.
      ++captureBusy; presentationPending = true;
      return false;
    }
    // A generic failure already counted the discard in applyPresentResult.
    // Clear the admission state before any throw so teardown cannot count the
    // same frame a second time.
    frameAdmitted = false; presentationPending = false;
    clearPendingBookkeeping();
    // A probe cell must survive a failed Present; the product path still throws.
    if (FAILED(hr) && !probeActive) throw hresult_error(hr, L"Present overlay failed");
    return false;
  }

  bool completeFlipPresentation(HRESULT hr) {
    const PresentApply outcome = applyPresentResult(hr, presentPacing);
    if (outcome == PresentApply::Presented) {
      if (hr == DXGI_STATUS_OCCLUDED) {
        // Occluded still consumes the frame: keep presenting without retrying.
        frameAdmitted = false; presentationPending = false;
        clearPendingBookkeeping();
        presenterDeviceLostAttempts = 0;
        return true;
      }
      notePresentSuccessful();
      return true;
    }
    if (hr == DXGI_ERROR_WAS_STILL_DRAWING) {
      // Must not happen on a blocking present; keep the admission so the frame
      // is re-presented rather than abandoned.
      ++captureBusy; presentationPending = true;
      return false;
    }
    frameAdmitted = false; presentationPending = false;
    clearPendingBookkeeping();
    if (outcome == PresentApply::DeviceLost) {
      recoverFlipDevice(hr);
      return true;
    }
    if (!probeActive) throw hresult_error(hr, L"Present overlay failed");
    return false;
  }

  // Max three consecutive device losses, then a fatal. Recovery itself is the
  // existing outer teardown: it drops the capture session so the next iteration
  // recreates the device and the overlay with the same presenter preference.
  void recoverFlipDevice(HRESULT hr) {
    ++presenterDeviceLostAttempts;
    warning("PRESENTER deviceLost hr=" + formatHex(hr) + " attempt=" + std::to_string(presenterDeviceLostAttempts));
    if (presenterDeviceLostAttempts > 3) {
      error("fatal: PRESENTER deviceLost attempts=3 hr=" + formatHex(hr));
      throw std::runtime_error("PRESENTER deviceLost attempts=3");
    }
    throw hresult_error(hr, L"Presenter device lost");
  }

  bool admitCapturedFrame(DWORD timeoutMs) {
    if (probeNoPresent) {
      // capture-only has no presentation queue to pace against: the waitable is
      // only re-signalled by a Present, and this cell never presents. Admitting
      // here would stall after the swap chain's initial free slots.
      if ((probeActive || captureStatsEnabled) && !frameAdmitted) {
        frameAdmitted = true;
        noteAdmission(presentPacing);
      }
      return true;
    }
    if (!frameLatencyHandle || frameAdmitted) return true;
    const DWORD result = MsgWaitForMultipleObjectsEx(1, &frameLatencyHandle, timeoutMs,
        QS_ALLINPUT, MWMO_INPUTAVAILABLE);
    if (result == WAIT_FAILED) throw hresult_error(HRESULT_FROM_WIN32(GetLastError()), L"Wait for capture presentation slot failed");
    if (result != WAIT_OBJECT_0) return false;
    // A ready slot remains ours if WGC has no new frame. Do not wait again and
    // consume a second signal until this frame has actually been presented.
    frameAdmitted = true;
    if (probeActive || captureStatsEnabled) noteAdmission(presentPacing);
    return true;
  }

  // Tick mode renders into the back buffer ahead of the compositor tick and
  // ends a GPU event query + flush. Completion is GPU-submitted ordering: the
  // submitted render is presentable at the next eligible tick because DXGI
  // flip/DComp queue ordering completes submitted GPU work before display; the
  // event query is kept for query-ready-age diagnostics only.
  // presentNow=false is used only by tick paths; source and display still take
  // the original presentOverlay() path unchanged.
  bool finishPreparedRender(bool presentNow, RenderPriorityGuard* priorityGuard = nullptr) {
    // Complete the render-scoped priority window before Present (or before
    // the tick path returns): bounded wait while boosted, then restore baseline.
    if (priorityGuard) priorityGuard->waitAndRestore();
    if (presentNow) return presentOverlay();
    if (!device || !context) return false;
    if (!tickRenderQuery) {
      D3D11_QUERY_DESC desc{}; desc.Query = D3D11_QUERY_EVENT; desc.MiscFlags = 0;
      const HRESULT hr = device->CreateQuery(&desc, &tickRenderQuery);
      if (FAILED(hr)) throw hresult_error(hr, L"Create tick render completion query failed");
    }
    context->End(tickRenderQuery.Get());
    context->Flush();
    tickRenderComplete = false;
    // Diagnostics: start of the render-flush -> GPU-ready wait (tick mode).
    tickStats.renderFlushQpc = qpc();
    tickStats.renderFlushPending = true;
    return true;
  }

  bool pollTickRenderComplete() {
    if (tickRenderComplete) return true;
    if (!tickRenderQuery || !context) return false;
    BOOL done = FALSE;
    const HRESULT hr = context->GetData(tickRenderQuery.Get(), &done, sizeof(done), D3D11_ASYNC_GETDATA_DONOTFLUSH);
    if (FAILED(hr)) { tickRenderQuery.Reset(); return false; }
    if (done) {
      tickRenderComplete = true;
      if (tickStats.renderFlushPending && tickStats.renderFlushQpc) {
        const double delay = qpcMs(qpc() - tickStats.renderFlushQpc);
        ++tickStats.flushToReadyExact;
        tickStats.flushToReadyExactSumMs += delay;
        if (delay > tickStats.flushToReadyExactMaxMs) tickStats.flushToReadyExactMaxMs = delay;
      }
      tickStats.renderFlushPending = false;
    }
    return done != FALSE;
  }

  // Drain-first tick admission: the caller has already drained/staged the
  // newest capture, so only now take the frame-latency waitable token without
  // blocking capture draining. A held token (pending rendered frame) stays held
  // across latest-wins replacement.
  bool tickBeginRender() {
    if (frameAdmitted) return true;
    if (!admitCapturedFrame(0)) { ++admissionTimeouts; return false; }
    return true;
  }

  void tickNoteRendered(long long timestamp100ns) {
    presentationPending = true;
    pendingTimestamp100ns = timestamp100ns;
    pendingSinceQpc = qpc();
    tickHasRenderedFrame = true;
    // renderPreparedFrame/render returned after finishPreparedRender flushed
    // the submitted draw, so the frame is presentable under GPU-submitted
    // ordering even though the diagnostic query is still pending.
    tickRenderSubmitted = true;
    tickRenderComplete = false;
    tickRenderedSerial = ++tickFrameSerial;
  }

  bool tickRenderPrepared(UINT inputWidth, UINT inputHeight, bool upscale, int sharpness) {
    // Never overwrite a rendered frame that is waiting for its tick (complete
    // or still in flight): it owns the back buffer and the admission token.
    if (presentationPending || tickHasRenderedFrame) return false;
    if (!tickBeginRender()) return false;
    const bool rendered = renderPreparedFrame(inputWidth, inputHeight, upscale, sharpness, false);
    if (!rendered) return false;
    tickNoteRendered(stagedFrameTimestamp100ns);
    return true;
  }

  bool tickRenderSynthetic(UINT inputWidth, UINT inputHeight, int sharpness) {
    if (presentationPending || tickHasRenderedFrame) return false;
    if (!tickBeginRender()) return false;
    if (!render(cropTexture.Get(), inputWidth, inputHeight, sharpness, false)) return false;
    tickNoteRendered(0);
    return true;
  }

  enum class TickPresentOutcome { Presented, Deferred, Occluded, Failed };

  TickPresentOutcome presentTickFrame() {
    const unsigned long long occludedBefore = presentPacing.occluded;
    const unsigned long long failuresBefore = presentPacing.failures;
    const bool accepted = presentOverlay();
    if (accepted) {
      // Query-ready-age diagnostics: a pending event query never blocked this
      // present (GPU-submitted ordering); record how old it was at Present.
      if (tickStats.renderFlushQpc) {
        const double age = qpcMs(qpc() - tickStats.renderFlushQpc);
        if (tickRenderComplete) {
          ++tickStats.presentQueryReady;
        } else {
          ++tickStats.presentQueryPending;
          tickStats.presentQueryAgeSumMs += age;
          if (age > tickStats.presentQueryAgeMaxMs) tickStats.presentQueryAgeMaxMs = age;
        }
      }
      ++tickStats.outcomePresented;
      return TickPresentOutcome::Presented;
    }
    if (presentationPending) { ++tickStats.outcomeDeferred; return TickPresentOutcome::Deferred; }
    if (presentPacing.occluded > occludedBefore) { ++tickStats.outcomeOccluded; return TickPresentOutcome::Occluded; }
    if (presentPacing.failures > failuresBefore) { ++tickStats.outcomeFailed; return TickPresentOutcome::Failed; }
    ++tickStats.outcomeFailed;
    return TickPresentOutcome::Failed;
  }

  void noteTickPresented() {
    const long long now = qpc();
    if (tickStats.lastPresentQpc) {
      const double gap = qpcMs(now - tickStats.lastPresentQpc);
      ++tickStats.presentGaps;
      tickStats.presentGapSumMs += gap;
      if (gap > tickStats.presentGapMaxMs) tickStats.presentGapMaxMs = gap;
      if (gap > 0.0 && (tickStats.presentGapMinMs <= 0.0 || gap < tickStats.presentGapMinMs))
        tickStats.presentGapMinMs = gap;
      if (tickPeriodMs > 0.0
          && gap < static_cast<double>(g_presentMinTicks) * tickPeriodMs - 1.0)
        ++tickStats.subMinTickPresents;
    }
    tickStats.lastPresentQpc = now;
    // Anchor min-ticks spacing to the accepted Present completion time so two
    // Present calls are never closer than minTicks*period - slack even when a
    // Present call itself took a few ms (GPU backpressure). Rare slow presents
    // can only push the next eligible tick later, never earlier.
    tickLastPresentEdgeQpc = now;
    tickHasLastPresent = true;
    tickLastPresentTick = compositorTick;
    tickHasLastPresentedSerial = true;
    tickLastPresentedSerial = tickRenderedSerial;
    tickHasRenderedFrame = false;
    tickRenderSubmitted = false;
    tickRenderComplete = false;
  }

  TickPlanDecision tickDecision() {
    // Never present a stale rendered frame: the existing 100 ms bound also
    // covers a frame that sat through an occlusion or a deferred present.
    if (presentationPending && frameAdmitted && tickHasRenderedFrame && pendingSinceQpc
        && qpcMs(qpc() - pendingSinceQpc) >= kPendingStaleMs) {
      discardStalePendingFrame();
      tickHasRenderedFrame = false;
      tickRenderSubmitted = false;
      tickRenderComplete = false;
    }
    // A newer staged capture never makes a submitted ready frame ineligible:
    // the ready frame is presented and the staged slot is rendered after it.
    const bool ready = tickReadyFrameHeld(presentationPending, frameAdmitted, tickHasRenderedFrame);
    // GPU-submitted ordering: a flushed render is presentable while the event
    // query is pending. Poll the query for diagnostics only.
    const bool submitted = ready && tickRenderSubmitted;
    const bool queryComplete = ready && (tickRenderComplete || pollTickRenderComplete());
    TickPlanInputs inputs;
    inputs.newFrame = ready;
    inputs.renderSubmitted = submitted;
    inputs.renderQueryComplete = queryComplete;
    inputs.frameAlreadyPresented = tickHasLastPresentedSerial && tickRenderedSerial == tickLastPresentedSerial;
    inputs.tick = compositorTick;
    inputs.hasLastPresent = tickHasLastPresent;
    inputs.lastPresentTick = tickLastPresentTick;
    inputs.minTicks = static_cast<unsigned>(g_presentMinTicks);
    // Live tick-spacing eligibility: measure wall-clock time since the previous
    // present tick edge against minTicks * compositor period. This keeps the
    // 2T grid when a tick edge was not observed (the loop was busy presenting
    // or rendering across it) instead of counting only observed waits and
    // stretching every such present to 3T. Without a known period the planner
    // falls back to the observed tick counter.
    if (tickHasLastPresent && tickPeriodMs > 0.0 && tickLastPresentEdgeQpc) {
      const double elapsed = qpcMs(qpc() - tickLastPresentEdgeQpc);
      inputs.tickSpacingKnown = true;
      inputs.tickSpacingOk = elapsed
          >= static_cast<double>(g_presentMinTicks) * tickPeriodMs - kTickSpacingSlackMs;
      if (elapsed > tickStats.decisionSpacingMaxMs) tickStats.decisionSpacingMaxMs = elapsed;
    }
    inputs.occluded = tickOccluded;
    inputs.clockAvailable = g_compositorClock.supported && !tickClockFailed;
    inputs.stop = g_stop.load();
    const TickPlanDecision decision = planTickPresent(inputs);
    if (inputs.newFrame && !inputs.renderQueryComplete && tickStats.renderFlushQpc) {
      const double age = qpcMs(qpc() - tickStats.renderFlushQpc);
      if (age > tickStats.incompleteAgeMaxMs) tickStats.incompleteAgeMaxMs = age;
    }
    ++tickStats.decisions;
    if (decision.action == TickPlanAction::Present) ++tickStats.planPresent;
    else if (std::strcmp(decision.reason, "min-ticks") == 0) ++tickStats.holdMinTicks;
    else if (std::strcmp(decision.reason, "render-incomplete") == 0) ++tickStats.holdRenderIncomplete;
    else if (std::strcmp(decision.reason, "no-new-frame") == 0) ++tickStats.holdNoFrame;
    else if (std::strcmp(decision.reason, "duplicate") == 0) ++tickStats.holdDuplicate;
    else if (std::strcmp(decision.reason, "same-tick") == 0) ++tickStats.holdSameTick;
    else if (std::strcmp(decision.reason, "occluded") == 0) ++tickStats.skipOccluded;
    else if (std::strcmp(decision.reason, "stop") == 0) ++tickStats.skipStop;
    else if (std::strcmp(decision.reason, "clock-unavailable") == 0) ++tickStats.holdClockUnavailable;
    return decision;
  }

  double presentedFpsNow() const {
    return (presenterStartQpc && presenterPresents)
        ? static_cast<double>(presenterPresents) * 1000.0 / qpcMs(qpc() - presenterStartQpc) : 0.0;
  }

  // Diagnostics: INFO COMPOSITION from DWM timing. A failure is reported once
  // per overlay as unavailable hr=.
  void emitCompositionInfo() {
    DWM_TIMING_INFO timing{};
    timing.cbSize = sizeof(timing);
    const HRESULT hr = DwmGetCompositionTimingInfo(nullptr, &timing);
    if (SUCCEEDED(hr)) {
      const double refreshHz = timing.rateRefresh.uiDenominator
          ? static_cast<double>(timing.rateRefresh.uiNumerator) / static_cast<double>(timing.rateRefresh.uiDenominator) : 0.0;
      const double rateCompose = timing.rateCompose.uiDenominator
          ? static_cast<double>(timing.rateCompose.uiNumerator) / static_cast<double>(timing.rateCompose.uiDenominator) : 0.0;
      // Compositor tick period for tick-cadence phase eligibility. Only accept
      // a plausible refresh; otherwise the first observed tick gap seeds it.
      if (refreshHz >= 30.0 && refreshHz <= 1000.0) tickPeriodMs = 1000.0 / refreshHz;
      statusLine("INFO COMPOSITION refreshHz=" + formatFixed(refreshHz, 3)
          + " rateCompose=" + formatFixed(rateCompose, 3)
          + " cDXRefresh=" + std::to_string(timing.cDXRefresh)
          + " hr=" + formatHex(hr));
    } else if (!compositionUnavailableReported) {
      compositionUnavailableReported = true;
      statusLine("INFO COMPOSITION refreshHz=unavailable rateCompose=unavailable cDXRefresh=unavailable hr="
          + formatHex(hr));
    }
  }

  // Shared by the periodic (~5 s) path and the teardown summary so both lines
  // carry the same fields and counters are never counted twice.
  void emitCaptureSummary() {
    try {
      probePresentedFps = presentedFpsNow();
      statusLine("INFO CAPTURE_SUMMARY renders=" + std::to_string(captureRenders)
          + " presents=" + std::to_string(capturePresents) + " busy=" + std::to_string(captureBusy)
          + " retryAttempts=" + std::to_string(captureRetries)
          + " abandoned=" + std::to_string(presentPacing.abandoned)
          + " presentStillDrawing=" + std::to_string(presentPacing.stillDrawing)
          + " presentFailures=" + std::to_string(presentPacing.failures)
          + " presentOccluded=" + std::to_string(presentPacing.occluded)
          + " superseded=" + std::to_string(presentPacing.superseded)
          + " duplicatePresents=" + std::to_string(presentPacing.duplicatePresents)
          + " presentedFps=" + formatFixed(probePresentedFps, 2)
          + " softwareAdmissionDepthMax=" + std::to_string(presentPacing.admissionDepthMax)
          + " cadence=" + presentCadenceName(g_presentCadence)
          + tickReportSuffix()
          + " pendingReplaced=" + std::to_string(presentPacing.pendingReplaced)
          + " staleTimeouts=" + std::to_string(presentPacing.staleTimeouts)
          + " admissionTimeouts=" + std::to_string(admissionTimeouts)
          + " ringFullTimeouts=" + std::to_string(wgcReleaseTimeouts)
          + " noCapture16Waits=" + std::to_string(noCapture16Waits)
          + " droppedStaged=" + std::to_string(droppedStaged)
          + " maxRingHeld=" + std::to_string(maxRingHeld)
          + (g_directSample ? " directSample=1 directSampleRenders=" + std::to_string(directSampleRenders)
              + " directSampleFallbacks=" + std::to_string(directSampleFallbacks) : std::string())
          + (g_gpuPriorityScope == GpuPriorityScope::Render && !g_gpuPriorityChoice.spec.off()
              ? " gpuPriorityScope=render gpuPriorityBoosts=" + std::to_string(gpuPriorityBoosts)
                + " gpuPriorityRestores=" + std::to_string(gpuPriorityRestores)
                + " gpuPriorityBoostFailures=" + std::to_string(gpuPriorityBoostFailures)
                + " gpuPriorityRestoreFailures=" + std::to_string(gpuPriorityRestoreFailures)
                + " gpuPriorityRenderTimeouts=" + std::to_string(gpuPriorityRenderTimeouts)
              : std::string()));
      const MouseDispatcher::AggregateStats mouseStats = g_mouseDispatcher.aggregateStats();
      if (mouseStats.timeouts || mouseStats.timeoutWarnings || mouseStats.droppedDowns ||
          mouseStats.suppressedUps || mouseStats.postedTargets || mouseStats.heldButtons) {
        statusLine("INFO MOUSE_FORWARD timeouts=" + std::to_string(mouseStats.timeouts)
            + " timeoutWarnings=" + std::to_string(mouseStats.timeoutWarnings)
            + " droppedDowns=" + std::to_string(mouseStats.droppedDowns)
            + " suppressedUps=" + std::to_string(mouseStats.suppressedUps)
            + " postedTargets=" + std::to_string(mouseStats.postedTargets)
            + " heldButtons=" + std::to_string(mouseStats.heldButtons));
      }
      if (captureStatsEnabled) reportCaptureTimings();
      if (captureStatsEnabled && g_presentCadence == PresentCadence::Tick && tickStats.waitSlices)
        emitTickStatsLine();
    } catch (...) {}
  }

  // Env-gated (ARC_POWER_CAPTURE_STATS=1) tick-pacing explanation line. Never
  // carries fallback= (the pre-registered invalid-cell rule matches
  // INFO PRESENT_TICK ... fallback=), and is emitted in tick mode only.
  void emitTickStatsLine() {
    const TickLoopStats& s = tickStats;
    const long long now = qpc();
    const double tickRate = (s.firstTickQpc && now > s.firstTickQpc)
        ? static_cast<double>(s.waitTicks) * 1000.0 / qpcMs(now - s.firstTickQpc) : 0.0;
    const double tickGapMean = s.tickGaps ? s.tickGapSumMs / s.tickGaps : 0.0;
    const double presentGapMean = s.presentGaps ? s.presentGapSumMs / s.presentGaps : 0.0;
    const double flushToReadyMean = s.flushToReadyExact
        ? s.flushToReadyExactSumMs / s.flushToReadyExact : 0.0;
    const double presentQueryAgeMean = s.presentQueryPending
        ? s.presentQueryAgeSumMs / s.presentQueryPending : 0.0;
    const double outsideMean = s.outsideWaitSamples ? s.outsideWaitSumMs / s.outsideWaitSamples : 0.0;
    statusLine("INFO TICK_STATS ticks=" + std::to_string(s.waitTicks)
        + " tickRate=" + formatFixed(tickRate, 2)
        + " periodMs=" + formatFixed(tickPeriodMs, 3)
        + " waitSlices=" + std::to_string(s.waitSlices)
        + " waitTimeouts=" + std::to_string(s.waitTimeouts)
        + " waitOccluded=" + std::to_string(s.waitOccluded)
        + " waitFailed=" + std::to_string(s.waitFailed)
        + " decisions=" + std::to_string(s.decisions)
        + " planPresent=" + std::to_string(s.planPresent)
        + " holdMinTicks=" + std::to_string(s.holdMinTicks)
        + " holdRenderIncomplete=" + std::to_string(s.holdRenderIncomplete)
        + " holdNoFrame=" + std::to_string(s.holdNoFrame)
        + " holdDuplicate=" + std::to_string(s.holdDuplicate)
        + " holdSameTick=" + std::to_string(s.holdSameTick)
        + " skipOccluded=" + std::to_string(s.skipOccluded)
        + " skipStop=" + std::to_string(s.skipStop)
        + " holdClockUnavailable=" + std::to_string(s.holdClockUnavailable)
        + " outcomePresented=" + std::to_string(s.outcomePresented)
        + " outcomeDeferred=" + std::to_string(s.outcomeDeferred)
        + " outcomeOccluded=" + std::to_string(s.outcomeOccluded)
        + " outcomeFailed=" + std::to_string(s.outcomeFailed)
        + " tickGapMean=" + formatFixed(tickGapMean, 3)
        + " tickGapMax=" + formatFixed(s.tickGapMaxMs, 3)
        + " missedTicks=" + std::to_string(s.missedTicks)
        + " presentGapMean=" + formatFixed(presentGapMean, 3)
        + " presentGapMin=" + formatFixed(s.presentGapMinMs, 3)
        + " presentGapMax=" + formatFixed(s.presentGapMaxMs, 3)
        + " subMinTickPresents=" + std::to_string(s.subMinTickPresents)
        + " flushToReadyCount=" + std::to_string(s.flushToReadyExact)
        + " flushToReadyMean=" + formatFixed(flushToReadyMean, 3)
        + " flushToReadyMax=" + formatFixed(s.flushToReadyExactMaxMs, 3)
        + " presentQueryReady=" + std::to_string(s.presentQueryReady)
        + " presentQueryPending=" + std::to_string(s.presentQueryPending)
        + " presentQueryAgeMean=" + formatFixed(presentQueryAgeMean, 3)
        + " presentQueryAgeMax=" + formatFixed(s.presentQueryAgeMaxMs, 3)
        + " incompleteAgeMax=" + formatFixed(s.incompleteAgeMaxMs, 3)
        + " spacingMax=" + formatFixed(s.decisionSpacingMaxMs, 3)
        + " outsideWaitMean=" + formatFixed(outsideMean, 3)
        + " outsideWaitMax=" + formatFixed(s.outsideWaitMaxMs, 3));
  }

  void maybeEmitPeriodicSummary() {
    if (!captureSummaryActive) return;
    const long long now = qpc();
    if (summaryStartQpc == 0) { summaryStartQpc = now; return; }
    if (qpcMs(now - summaryStartQpc) < kCaptureSummaryMs) return;
    summaryStartQpc = now;
    emitCompositionInfo();
    emitCaptureSummary();
  }

  void teardownPresenterObjects() noexcept {
    // A frame still admitted or rendered when the overlay is torn down never
    // reached the display. Count that discard before dropping the objects.
    discardPendingFrame();
    resetTickOverlayState();
    compositionVisual.Reset(); compositionTarget.Reset(); compositionDevice.Reset();
    flipTargets.clear(); flipSwapChain.Reset();
    if (frameLatencyHandle) CloseHandle(frameLatencyHandle);
    frameLatencyHandle = nullptr; frameAdmitted = false;
    backBufferRtv.Reset();
    swapChain.Reset();
    if (overlay) DestroyWindow(overlay);
    overlay = nullptr; overlayVisible = false;
    g_overlayHit = OverlayHitState{};
  }

  void destroyOverlay() noexcept {
    // Include any still-pending frame in the summary, then tear down.
    discardPendingFrame();
    clearWgcReleaseRing();
    clearPendingBookkeeping();
    if (captureSummaryActive || ((captureStatsEnabled || probeActive) && frameLatencyHandle)) {
      emitCaptureSummary();
    }
    captureSummaryActive = false;
    summaryStartQpc = 0;
    captureStatsEnabled = false;
    captureTimings.clear(); captureSubmissionGaps.clear(); lastCaptureTimestamp = lastSubmissionQpc = 0;
    captureRenders = capturePresents = captureBusy = captureRetries = 0;
    directSampleRenders = directSampleFallbacks = 0;
    gpuPriorityBoosts = gpuPriorityRestores = 0;
    gpuPriorityBoostFailures = gpuPriorityRestoreFailures = gpuPriorityRenderTimeouts = 0;
    clearMouseForwarding(overlay);
    cropSrv.Reset(); cropTexture.Reset(); cropFormat = DXGI_FORMAT_UNKNOWN;
    horizontalSrv.Reset(); horizontalRtv.Reset(); horizontalTexture.Reset(); scaledSrv.Reset(); scaledRtv.Reset(); scaledTexture.Reset();
    easuTargetUav.Reset(); easuTargetSrv.Reset(); easuTargetTexture.Reset();
    finalTargetUav.Reset(); finalTargetSrv.Reset(); finalTargetTexture.Reset();
    rcasSrv.Reset(); rcasRtv.Reset(); rcasTexture.Reset();
    if (context) context->OMSetRenderTargets(0, nullptr, nullptr);
    teardownPresenterObjects();
    resetTickOverlayState();
    width = height = sourceWidth = sourceHeight = 0; viewport = {}; hitRegion = {}; hitRegionApplied = false; asrMode = false;
    sourceRefreshPending = true; presentationPending = false; hasRenderedContent = false;
    lastPresentAttemptQpc = 0; stagedFrameTimestamp100ns = 0;
  }

  // Keep side bars out of the window shape so desktop/taskbar hit testing passes through there.
  void setOverlayHitRegion(const RECT& region) {
    if (!overlay || (hitRegionApplied && rectEqual(hitRegion, region))) return;
    if (flipPresenter()) {
      // SetWindowRgn forces composition, so the flip path keeps the shape for
      // WM_NCHITTEST instead of applying a window region.
      g_overlayHit.region = region;
      hitRegion = region; hitRegionApplied = true;
      return;
    }
    HRGN shape = CreateRectRgn(region.left, region.top, region.right, region.bottom);
    if (!shape) throw hresult_error(HRESULT_FROM_WIN32(GetLastError()), L"Create ASR overlay input region failed");
    if (!SetWindowRgn(overlay, shape, TRUE)) {
      DeleteObject(shape);
      throw hresult_error(HRESULT_FROM_WIN32(GetLastError()), L"Set ASR overlay input region failed");
    }
    hitRegion = region;
    hitRegionApplied = true;
  }

  // Flip model alternates buffers, so the RTV must follow the current back
  // buffer. The legacy presenter keeps its single GetBuffer(0) target.
  bool selectBackBufferTarget() {
    if (!flipPresenter()) return true;
    if (!flipSwapChain || !swapChain) return false;
    const UINT index = flipSwapChain->GetCurrentBackBufferIndex();
    ComPtr<ID3D11Texture2D> buffer;
    HRESULT hr = swapChain->GetBuffer(index, IID_PPV_ARGS(&buffer));
    if (FAILED(hr)) {
      // Some DX11 flip drivers only expose the current buffer through index 0
      // and keep GetCurrentBackBufferIndex at 0.
      if (index == 0 || FAILED(hr = swapChain->GetBuffer(0, IID_PPV_ARGS(&buffer)))) return false;
    }
    for (const auto& target : flipTargets) {
      if (target.texture == buffer.Get()) { backBufferRtv = target.rtv; return true; }
    }
    flipTargets.clear();  // the exposed buffer changed: stale targets cannot be presented
    FlipTarget target;
    target.texture = buffer.Get();
    target.index = index;
    if (FAILED(hr = device->CreateRenderTargetView(buffer.Get(), nullptr, &target.rtv))) return false;
    flipTargets.push_back(std::move(target));
    backBufferRtv = flipTargets.front().rtv;
    return true;
  }

  bool render(ID3D11Texture2D* source, UINT sourceWidth, UINT sourceHeight, int percent, bool presentNow = true) {
    if (!swapChain || !overlay || !backBufferRtv || !cropSrv) return false;
    beginRenderedFrame();
    if (!selectBackBufferTarget()) return false;
    D3D11_TEXTURE2D_DESC sourceDesc{}; source->GetDesc(&sourceDesc);
    D3D11_VIEWPORT vp{0,0,static_cast<float>(width),static_cast<float>(height),0,1};
    context->RSSetState(rasterizer.Get()); context->RSSetViewports(1, &vp);
    context->OMSetRenderTargets(1, backBufferRtv.GetAddressOf(), nullptr);
    context->VSSetShader(vertexShader.Get(), nullptr, 0); context->PSSetShader(pixelShader.Get(), nullptr, 0);
    context->PSSetShaderResources(0, 1, cropSrv.GetAddressOf()); context->PSSetSamplers(0, 1, sampler.GetAddressOf());
    const float params[24]{1.0f / static_cast<float>(sourceWidth), 1.0f / static_cast<float>(sourceHeight), static_cast<float>(percent) / 100.0f, 0};
    context->UpdateSubresource(constants.Get(), 0, nullptr, params, 0, 0); context->PSSetConstantBuffers(0, 1, constants.GetAddressOf());
    context->IASetInputLayout(nullptr); context->IASetPrimitiveTopology(D3D11_PRIMITIVE_TOPOLOGY_TRIANGLELIST); context->Draw(3, 0);
    ID3D11ShaderResourceView* nullView = nullptr; context->PSSetShaderResources(0, 1, &nullView);
    return finishPreparedRender(presentNow);
  }

  bool renderASR(ID3D11Texture2D* source, UINT inputWidth, UINT inputHeight) {
    if (!swapChain || !overlay || !backBufferRtv || !cropSrv || !inputWidth || !inputHeight) return false;
    beginRenderedFrame();
    if (!selectBackBufferTarget()) return false;
    const UINT targetWidth = static_cast<UINT>(viewport.right - viewport.left);
    const UINT targetHeight = static_cast<UINT>(viewport.bottom - viewport.top);
    if (!targetWidth || !targetHeight) return false;
    HRESULT hr;
    D3D11_TEXTURE2D_DESC textureDesc{};
    if (horizontalTexture) horizontalTexture->GetDesc(&textureDesc);
    D3D11_TEXTURE2D_DESC scaledDesc{};
    if (scaledTexture) scaledTexture->GetDesc(&scaledDesc);
    if (!horizontalTexture || textureDesc.Width != targetWidth || textureDesc.Height != inputHeight ||
        !scaledTexture || scaledDesc.Width != targetWidth || scaledDesc.Height != targetHeight || cropFormat == DXGI_FORMAT_UNKNOWN) {
      horizontalSrv.Reset(); horizontalRtv.Reset(); horizontalTexture.Reset(); scaledSrv.Reset(); scaledRtv.Reset(); scaledTexture.Reset();
      D3D11_TEXTURE2D_DESC desc{}; desc.Width = targetWidth; desc.Height = inputHeight; desc.MipLevels = 1; desc.ArraySize = 1;
      desc.Format = cropFormat; desc.SampleDesc.Count = 1; desc.Usage = D3D11_USAGE_DEFAULT;
      desc.BindFlags = D3D11_BIND_SHADER_RESOURCE | D3D11_BIND_RENDER_TARGET;
      if (FAILED(hr = device->CreateTexture2D(&desc, nullptr, &horizontalTexture))) throw hresult_error(hr, L"Create Lanczos horizontal texture failed");
      if (FAILED(hr = device->CreateShaderResourceView(horizontalTexture.Get(), nullptr, &horizontalSrv))) throw hresult_error(hr, L"Create Lanczos horizontal SRV failed");
      if (FAILED(hr = device->CreateRenderTargetView(horizontalTexture.Get(), nullptr, &horizontalRtv))) throw hresult_error(hr, L"Create Lanczos horizontal RTV failed");
      desc.Height = targetHeight;
      if (FAILED(hr = device->CreateTexture2D(&desc, nullptr, &scaledTexture))) throw hresult_error(hr, L"Create Lanczos output texture failed");
      if (FAILED(hr = device->CreateShaderResourceView(scaledTexture.Get(), nullptr, &scaledSrv))) throw hresult_error(hr, L"Create Lanczos output SRV failed");
      if (FAILED(hr = device->CreateRenderTargetView(scaledTexture.Get(), nullptr, &scaledRtv))) throw hresult_error(hr, L"Create Lanczos output RTV failed");
    }
    context->RSSetState(rasterizer.Get());
    context->VSSetShader(vertexShader.Get(), nullptr, 0);
    context->PSSetShader(lanczosPixelShader.Get(), nullptr, 0);
    context->PSSetSamplers(0, 1, sampler.GetAddressOf());
    context->IASetInputLayout(nullptr); context->IASetPrimitiveTopology(D3D11_PRIMITIVE_TOPOLOGY_TRIANGLELIST);
    float params[24]{static_cast<float>(inputWidth), static_cast<float>(inputHeight), static_cast<float>(targetWidth), static_cast<float>(targetHeight), 0,0,0,0};
    ID3D11ShaderResourceView* sourceView = cropSrv.Get();
    ID3D11RenderTargetView* targetView = horizontalRtv.Get();
    D3D11_VIEWPORT passViewport{0,0,static_cast<float>(targetWidth),static_cast<float>(inputHeight),0,1};
    context->RSSetViewports(1, &passViewport); context->OMSetRenderTargets(1, &targetView, nullptr);
    context->PSSetShaderResources(0, 1, &sourceView); params[4] = 0;
    context->UpdateSubresource(constants.Get(), 0, nullptr, params, 0, 0); context->PSSetConstantBuffers(0, 1, constants.GetAddressOf()); context->Draw(3, 0);
    ID3D11ShaderResourceView* nullView = nullptr; context->PSSetShaderResources(0, 1, &nullView);
    sourceView = horizontalSrv.Get(); targetView = scaledRtv.Get(); params[4] = 1;
    passViewport = D3D11_VIEWPORT{0,0,static_cast<float>(targetWidth),static_cast<float>(targetHeight),0,1};
    context->RSSetViewports(1, &passViewport); context->OMSetRenderTargets(1, &targetView, nullptr);
    context->PSSetShaderResources(0, 1, &sourceView);
    context->UpdateSubresource(constants.Get(), 0, nullptr, params, 0, 0); context->Draw(3, 0);
    context->PSSetShaderResources(0, 1, &nullView);

    const float black[4]{0,0,0,1}; context->OMSetRenderTargets(1, backBufferRtv.GetAddressOf(), nullptr);
    context->ClearRenderTargetView(backBufferRtv.Get(), black);
    D3D11_VIEWPORT outputViewport{static_cast<float>(viewport.left), static_cast<float>(viewport.top), static_cast<float>(targetWidth), static_cast<float>(targetHeight),0,1};
    context->RSSetViewports(1, &outputViewport); context->PSSetShader(pixelShader.Get(), nullptr, 0);
    context->PSSetShaderResources(0, 1, scaledSrv.GetAddressOf());
    const float sharpenParams[24]{1.0f / targetWidth, 1.0f / targetHeight, 0, 0};
    context->UpdateSubresource(constants.Get(), 0, nullptr, sharpenParams, 0, 0); context->Draw(3, 0);
    context->PSSetShaderResources(0, 1, &nullView);
    return presentOverlay();
  }
};

// CPU-only probe: pins the DDA cadence counters and the exact report line.
// Synthetic timings only; it never opens a duplication session.
bool nativeDdaCadenceProbe() {
  Runtime runtime;
  runtime.ddaCadenceEnabled = true;
  LARGE_INTEGER frequency{};
  QueryPerformanceFrequency(&frequency);
  const long long oneMs = (std::max)(1LL, frequency.QuadPart / 1000);
  const long long base = Runtime::qpc();
  // Pretend the session began one second ago so the report has a sane span.
  runtime.ddaCadenceStartQpc = base - 1000 * oneMs;
  runtime.noteDdaAcquire(base, base + 2 * oneMs, S_OK);
  runtime.noteDdaAcquire(base + 2 * oneMs, base + 4 * oneMs, DXGI_ERROR_WAIT_TIMEOUT);
  runtime.noteDdaAcquire(base + 4 * oneMs, base + 5 * oneMs, S_OK);
  runtime.noteDdaIdleWait(base + 6 * oneMs, base + 8 * oneMs);
  runtime.noteDdaIdleWait(base + 8 * oneMs, base + 10 * oneMs);
  runtime.ddaPresentTicks = 5 * oneMs;
  bool valid = runtime.ddaAcquires == 3 && runtime.ddaFrames == 2
      && runtime.ddaTimeouts == 1 && runtime.ddaIdleWaits == 2
      && runtime.ddaAcquireTicks == 5 * oneMs && runtime.ddaIdleWaitTicks == 4 * oneMs
      && runtime.ddaPresentTicks == 5 * oneMs
      && runtime.ddaCadenceStartQpc == base - 1000 * oneMs;
  runtime.reportDdaCadence();
  valid = valid && runtime.ddaAcquires == 0 && runtime.ddaFrames == 0 && runtime.ddaTimeouts == 0
      && runtime.ddaIdleWaits == 0 && runtime.ddaCadenceStartQpc == 0;
  if (!valid) { error("dda-cadence probe failed"); return false; }
  std::cout << "dda-cadence-probe PASS acquires=3 frames=2 timeouts=1 idleWaits=2 reset=1" << std::endl;
  return true;
}


// CPU-only regression probe: no device, capture session, window or input hook.
bool nativeCapturePacingProbe() {
  Runtime runtime;
  runtime.frameLatencyHandle = CreateEventW(nullptr, FALSE, TRUE, nullptr);
  if (!runtime.frameLatencyHandle) return false;
  bool valid = runtime.admitCapturedFrame(0) && runtime.frameAdmitted;
  // No source frame arrived: the consumed auto-reset signal must stay latched.
  valid = valid && WaitForSingleObject(runtime.frameLatencyHandle, 0) == WAIT_TIMEOUT
      && runtime.admitCapturedFrame(0);
  valid = valid && !runtime.completePresentation(DXGI_ERROR_WAS_STILL_DRAWING)
      && runtime.presentationPending && runtime.frameAdmitted && runtime.admitCapturedFrame(0);
  valid = valid && runtime.completePresentation(S_OK) && !runtime.presentationPending
      && !runtime.frameAdmitted && !runtime.admitCapturedFrame(0);
  // Successful output cannot be replayed while waiting for a new source frame.
  SetEvent(runtime.frameLatencyHandle);
  valid = valid && runtime.admitCapturedFrame(0) && !runtime.presentationPending;
  runtime.presentationPending = true;
  runtime.destroyOverlay();
  valid = valid && !runtime.frameLatencyHandle && !runtime.frameAdmitted && !runtime.presentationPending;

  // Admission depth is derived from real admissions, never seeded. This is the
  // helper's software admission depth, not the DXGI/DWM queue depth.
  PresentPacing admitted;
  noteAdmission(admitted);
  noteAdmission(admitted);
  valid = valid && admitted.pendingDepth == 2 && admitted.admissionDepthMax == 2;
  valid = valid && applyPresentResult(S_OK, admitted) == PresentApply::Presented
      && admitted.abandoned == 0 && admitted.presented == 1 && admitted.pendingDepth == 1;
  valid = valid && applyPresentResult(S_OK, admitted) == PresentApply::Presented
      && admitted.presented == 2 && admitted.pendingDepth == 0 && admitted.admissionDepthMax == 2;

  // A full software admission must BLOCK, never abandon: a successful present
  // clears the admission without incrementing abandoned.
  PresentPacing fullQueue;
  noteAdmission(fullQueue);
  valid = valid && applyPresentResult(S_OK, fullQueue) == PresentApply::Presented
      && fullQueue.abandoned == 0 && fullQueue.presented == 1 && fullQueue.pendingDepth == 0
      && fullQueue.admissionDepthMax == 1;
  // A spurious rejection on the blocking path defers the admitted frame; it is
  // re-presented, never dropped.
  PresentPacing spuriousBusy;
  noteAdmission(spuriousBusy);
  valid = valid && applyPresentResult(DXGI_ERROR_WAS_STILL_DRAWING, spuriousBusy) == PresentApply::Deferred
      && spuriousBusy.abandoned == 0 && spuriousBusy.pendingDepth == 1 && spuriousBusy.stillDrawing == 1;
  // Legacy DO_NOT_WAIT also deferred instead of abandoning.
  PresentPacing legacyBusy;
  noteAdmission(legacyBusy);
  valid = valid && applyPresentResult(DXGI_ERROR_WAS_STILL_DRAWING, legacyBusy) == PresentApply::Deferred
      && legacyBusy.abandoned == 0 && legacyBusy.pendingDepth == 1;
  // A device loss discards the admitted frame.
  PresentPacing deviceLost;
  noteAdmission(deviceLost);
  valid = valid && applyPresentResult(DXGI_ERROR_DEVICE_REMOVED, deviceLost) == PresentApply::DeviceLost
      && deviceLost.abandoned == 1 && deviceLost.failures == 1 && deviceLost.pendingDepth == 0;
  // A generic Present failure also discards the rendered frame; abandoned must
  // increment, not be hidden behind a later redraw.
  PresentPacing genericFailure;
  noteAdmission(genericFailure);
  valid = valid && applyPresentResult(E_FAIL, genericFailure) == PresentApply::Deferred
      && genericFailure.abandoned == 1 && genericFailure.failures == 1 && genericFailure.pendingDepth == 0;
  // Through the real completion path the discard is counted once, and a later
  // teardown must not count the same frame again.
  Runtime failedFrame;
  failedFrame.probeActive = true;
  failedFrame.frameAdmitted = true;
  noteAdmission(failedFrame.presentPacing);
  valid = valid && !failedFrame.completePresentation(E_FAIL)
      && failedFrame.presentPacing.abandoned == 1 && failedFrame.presentPacing.pendingDepth == 0
      && !failedFrame.frameAdmitted && !failedFrame.presentationPending;
  failedFrame.teardownPresenterObjects();
  valid = valid && failedFrame.presentPacing.abandoned == 1;
  // The product path throws after counting; teardown must still not double-count.
  Runtime throwingFailure;
  throwingFailure.frameAdmitted = true;
  noteAdmission(throwingFailure.presentPacing);
  bool failureThrew = false;
  try { throwingFailure.completePresentation(E_FAIL); } catch (const hresult_error&) { failureThrew = true; }
  throwingFailure.teardownPresenterObjects();
  valid = valid && failureThrew && throwingFailure.presentPacing.abandoned == 1;

  // A redraw that replaces a still-pending (busy) image counts the discard.
  Runtime redraw;
  redraw.frameAdmitted = true;
  redraw.presentationPending = true;
  noteAdmission(redraw.presentPacing);
  redraw.beginRenderedFrame();
  valid = valid && redraw.presentPacing.abandoned == 1 && redraw.presentPacing.pendingDepth == 0
      && !redraw.frameAdmitted && !redraw.presentationPending;
  // Teardown with a pending frame counts it too.
  Runtime teardown;
  teardown.frameAdmitted = true;
  teardown.presentationPending = true;
  noteAdmission(teardown.presentPacing);
  teardown.teardownPresenterObjects();
  valid = valid && teardown.presentPacing.abandoned == 1 && teardown.presentPacing.pendingDepth == 0
      && !teardown.frameAdmitted && !teardown.presentationPending;

  // Latest-wins replacement keeps the admission token and pending depth,
  // never abandons, and beginRenderedFrame consumes the one-shot marker.
  Runtime replaced;
  replaced.frameLatencyHandle = CreateEventW(nullptr, FALSE, TRUE, nullptr);
  if (!replaced.frameLatencyHandle) return false;
  replaced.frameAdmitted = true;
  replaced.presentationPending = true;
  replaced.pendingTimestamp100ns = 100;
  noteAdmission(replaced.presentPacing);
  replaced.replacePendingFrame();
  valid = valid && replaced.presentPacing.pendingReplaced == 1
      && replaced.presentPacing.abandoned == 0 && replaced.presentPacing.pendingDepth == 1
      && replaced.frameAdmitted && replaced.presentationPending && replaced.pendingReplacement;
  replaced.beginRenderedFrame();
  valid = valid && !replaced.pendingReplacement && replaced.frameAdmitted
      && replaced.presentationPending && replaced.presentPacing.abandoned == 0
      && replaced.presentPacing.pendingDepth == 1;
  replaced.replacePendingFrame();
  valid = valid && replaced.presentPacing.pendingReplaced == 2 && replaced.pendingReplacement
      && replaced.presentPacing.abandoned == 0 && replaced.presentPacing.pendingDepth == 1;
  Runtime notPending;
  notPending.replacePendingFrame();
  valid = valid && notPending.presentPacing.pendingReplaced == 0 && !notPending.pendingReplacement;
  // A successful Present then clears the token and pending bookkeeping, so no
  // second accepted Present can be produced for the same accepted image.
  valid = valid && replaced.completePresentation(S_OK)
      && replaced.presentPacing.presented == 1 && replaced.presentPacing.abandoned == 0
      && replaced.presentPacing.pendingReplaced == 2 && replaced.presentPacing.pendingDepth == 0
      && !replaced.frameAdmitted && !replaced.presentationPending
      && !replaced.pendingReplacement && replaced.pendingTimestamp100ns == 0
      && replaced.pendingSinceQpc == 0;
  valid = valid && pendingDecision(PendingInputs{replaced.presentationPending, false, false, 0.0, 0.0})
          == PendingDecision::Wait;
  replaced.destroyOverlay();

  // Stale timeout counts staleTimeouts and abandoned exactly once; repeat calls
  // and calls with nothing pending are no-ops.
  Runtime stale;
  stale.frameAdmitted = true;
  stale.presentationPending = true;
  stale.pendingTimestamp100ns = 55;
  noteAdmission(stale.presentPacing);
  stale.discardStalePendingFrame();
  valid = valid && stale.presentPacing.staleTimeouts == 1 && stale.presentPacing.abandoned == 1
      && stale.presentPacing.pendingDepth == 0 && !stale.frameAdmitted && !stale.presentationPending
      && stale.pendingTimestamp100ns == 0;
  stale.discardStalePendingFrame();
  valid = valid && stale.presentPacing.staleTimeouts == 1 && stale.presentPacing.abandoned == 1;
  Runtime staleNoop;
  staleNoop.discardStalePendingFrame();
  valid = valid && staleNoop.presentPacing.staleTimeouts == 0
      && staleNoop.presentPacing.abandoned == 0;

  // Pure pending decision sequence: newer capture replaces, retry waits for
  // kPendingRetryMs, stale discards at kPendingStaleMs (ahead of retry).
  valid = valid && pendingDecision(PendingInputs{true, true, true, 250.0, 250.0})
          == PendingDecision::ReplaceAndPresent
      && pendingDecision(PendingInputs{true, true, true, kPendingStaleMs + 1.0, 50.0})
          == PendingDecision::ReplaceAndPresent
      && pendingDecision(PendingInputs{true, true, false, 10.0, 20.0}) == PendingDecision::RetryPresent
      && pendingDecision(PendingInputs{true, false, false, 10.0, kPendingRetryMs - 0.001})
          == PendingDecision::Wait
      && pendingDecision(PendingInputs{true, false, false, 10.0, kPendingRetryMs})
          == PendingDecision::RetryPresent
      && pendingDecision(PendingInputs{true, false, false, kPendingStaleMs - 0.001, 50.0})
          == PendingDecision::RetryPresent
      && pendingDecision(PendingInputs{true, false, false, kPendingStaleMs, 0.0})
          == PendingDecision::DiscardStale
      && pendingDecision(PendingInputs{true, true, false, kPendingStaleMs, 0.0})
          == PendingDecision::DiscardStale
      && pendingDecision(PendingInputs{false, false, false, 500.0, 500.0}) == PendingDecision::Wait;

  // Re-baselined sub-frame retry floor (2 ms) and admission ordering policy:
  // admission is taken before draining/staging when not pending; a pending
  // image keeps its held token (never waited/dropped).
  valid = valid && kPendingRetryMs <= 2.0 && kPendingStaleMs == 100.0
      && pendingDecision(PendingInputs{true, false, false, 10.0, 1.999}) == PendingDecision::Wait
      && pendingDecision(PendingInputs{true, false, false, 10.0, 2.0}) == PendingDecision::RetryPresent
      && wgcAdmitPhase(false, true, false) == WgcAdmitPhase::BeforeDrain
      && wgcAdmitPhase(false, false, false) == WgcAdmitPhase::AfterOverlayCreate
      && wgcAdmitPhase(false, true, true) == WgcAdmitPhase::Held
      && wgcAdmitPhase(true, true, true) == WgcAdmitPhase::Held;

  valid = valid && !WindowCapture::configureMinUpdateInterval(nullptr, 0, nullptr);
  valid = valid && !WindowCapture::configureCaptureBorder(nullptr, nullptr);
  std::cout << "capture-pacing-probe " << (valid ? "PASS" : "FAIL")
      << " flipFullQueueAbandoned=" << fullQueue.abandoned
      << " flipFullQueueBlocked=1"
      << " admissionDepthMax=" << admitted.admissionDepthMax
      << " pendingReplaced=" << replaced.presentPacing.pendingReplaced
      << " staleTimeouts=" << stale.presentPacing.staleTimeouts
      << " decision=ReplaceAndPresent|RetryPresent|DiscardStale|Wait"
      << " retryMs=2 admission=before-drain|after-overlay|held"
      << " discarded=" << (genericFailure.abandoned + redraw.presentPacing.abandoned
          + teardown.presentPacing.abandoned)
      << std::endl;
  return valid;
}

// WARP/staging probe for the early WGC frame release ring: no WGC session or
// real capture is created. It proves the 2-slot bound, that a staged frame is
// retained until its copy query completes (GetData returns S_OK), that the
// copied crop holds the expected pixels, and that teardown clears the ring.
bool nativeWgcReleaseProbe() {
  try {
    const D3D_FEATURE_LEVEL levels[] = {D3D_FEATURE_LEVEL_11_0};
    ComPtr<ID3D11Device> device;
    ComPtr<ID3D11DeviceContext> context;
    D3D_FEATURE_LEVEL level{};
    HRESULT hr = D3D11CreateDevice(nullptr, D3D_DRIVER_TYPE_WARP, nullptr, D3D11_CREATE_DEVICE_BGRA_SUPPORT,
        levels, 1, D3D11_SDK_VERSION, &device, &level, &context);
    if (FAILED(hr)) throw std::runtime_error("WARP device creation failed (" + formatHex(hr) + ")");
    const auto createSource = [&](UINT width, UINT height, uint8_t fill) {
      D3D11_TEXTURE2D_DESC desc{}; desc.Width = width; desc.Height = height; desc.MipLevels = 1; desc.ArraySize = 1;
      desc.Format = DXGI_FORMAT_B8G8R8A8_UNORM; desc.SampleDesc.Count = 1; desc.Usage = D3D11_USAGE_DEFAULT;
      desc.BindFlags = D3D11_BIND_SHADER_RESOURCE;
      std::vector<uint8_t> bytes(static_cast<size_t>(width) * height * 4, fill);
      for (size_t index = 3; index < bytes.size(); index += 4) bytes[index] = 255;
      D3D11_SUBRESOURCE_DATA initial{}; initial.pSysMem = bytes.data(); initial.SysMemPitch = width * 4;
      ComPtr<ID3D11Texture2D> texture;
      const HRESULT created = device->CreateTexture2D(&desc, &initial, &texture);
      if (FAILED(created)) throw std::runtime_error("create WGC release probe source failed (" + formatHex(created) + ")");
      return texture;
    };
    constexpr UINT width = 8, height = 8;
    auto makeFrame = [&](uint8_t fill, long long timestamp) {
      WindowCapture::Frame frame;
      frame.texture = createSource(width, height, fill);
      frame.width = width; frame.height = height; frame.timestamp100ns = timestamp;
      return frame;
    };
    Runtime runtime;
    runtime.device = device;
    runtime.context = context;
    bool valid = runtime.hasFreeWgcReleaseSlot() && Runtime::kWgcReleaseSlots == 2
        && WindowCapture::kFramePoolCapacity == 3
        && Runtime::kWgcReleaseSlots < WindowCapture::kFramePoolCapacity;

    // 1. A copy query completes and frees its ring slot WITHOUT any Present and
    // without an explicit caller Flush: stageCapturedFrame itself must flush.
    // The frame stays retained until poll observes GetData done.
    WindowCapture::Frame first = makeFrame(11, 100);
    const bool stagedFirst = runtime.stageCapturedFrame(std::move(first), 0, 0, width, height);
    const bool retainedBeforePoll = stagedFirst && runtime.wgcReleaseRing[0].inUse
        && runtime.wgcReleaseRing[0].frame.valid() && runtime.wgcFramesReleased == 0
        && runtime.hasPendingWgcRelease() && runtime.maxRingHeld == 1
        && runtime.stagedFrameTimestamp100ns == 100;
    bool releasedWithoutPresent = false;
    const auto releaseDeadline = std::chrono::steady_clock::now() + std::chrono::milliseconds(1000);
    while (std::chrono::steady_clock::now() < releaseDeadline) {
      runtime.pollWgcReleases();
      if (!runtime.wgcReleaseRing[0].inUse) { releasedWithoutPresent = true; break; }
      std::this_thread::yield();
    }
    const bool releasedCleanly = releasedWithoutPresent && runtime.wgcFramesReleased == 1
        && !runtime.wgcReleaseRing[0].frame.valid();
    valid = valid && stagedFirst && retainedBeforePoll && releasedCleanly;

    // Verify the copy produced the expected pixels before its WGC frame released.
    D3D11_TEXTURE2D_DESC cropDesc{};
    runtime.cropTexture->GetDesc(&cropDesc);
    cropDesc.Usage = D3D11_USAGE_STAGING; cropDesc.BindFlags = 0;
    cropDesc.CPUAccessFlags = D3D11_CPU_ACCESS_READ; cropDesc.MiscFlags = 0;
    ComPtr<ID3D11Texture2D> staging;
    hr = device->CreateTexture2D(&cropDesc, nullptr, &staging);
    if (FAILED(hr)) throw std::runtime_error("create crop staging failed (" + formatHex(hr) + ")");
    context->CopyResource(staging.Get(), runtime.cropTexture.Get());
    D3D11_MAPPED_SUBRESOURCE mapped{};
    hr = context->Map(staging.Get(), 0, D3D11_MAP_READ, 0, &mapped);
    if (FAILED(hr)) throw std::runtime_error("map crop staging failed (" + formatHex(hr) + ")");
    const auto* pixel = static_cast<const uint8_t*>(mapped.pData);
    const bool copyVerified = pixel[0] == 11 && pixel[1] == 11 && pixel[2] == 11 && pixel[3] == 255;
    context->Unmap(staging.Get(), 0);
    valid = valid && copyVerified;

    // 2. Deterministic full-ring timeout branch: two slots with queries that
    // were never End'ed cannot complete. A third stage must time out without
    // closing or overwriting either retained frame.
    // Probe-only stall hook makes the release queries look pending so the
    // full-ring timeout and reset-recovery paths are deterministic regardless
    // of driver timing.
    runtime.probeStallWgcRelease = true;
    const auto installStuckSlot = [&](size_t index, uint8_t fill) {
      WindowCapture::Frame frame = makeFrame(fill, 700 + static_cast<long long>(index));
      D3D11_QUERY_DESC queryDesc{}; queryDesc.Query = D3D11_QUERY_EVENT; queryDesc.MiscFlags = 0;
      const HRESULT queryHr = device->CreateQuery(&queryDesc, &runtime.wgcReleaseRing[index].query);
      if (FAILED(queryHr)) throw std::runtime_error("create stuck release query failed (" + formatHex(queryHr) + ")");
      runtime.wgcReleaseRing[index].frame = std::move(frame);
      runtime.wgcReleaseRing[index].inUse = true;
      runtime.wgcReleaseRing[index].submitted = true;
    };
    installStuckSlot(0, 77);
    installStuckSlot(1, 88);
    const unsigned long long releasedBeforeTimeout = runtime.wgcFramesReleased;
    const unsigned long long timeoutsBefore = runtime.wgcReleaseTimeouts;
    WindowCapture::Frame candidate = makeFrame(55, 999);
    const bool stagedCandidate = runtime.stageCapturedFrame(std::move(candidate), 0, 0, width, height);
    const bool fullRingTimeoutNoEarlyClose = !stagedCandidate
        && runtime.wgcReleaseTimeouts == timeoutsBefore + 1
        && runtime.wgcReleaseRing[0].inUse && runtime.wgcReleaseRing[0].frame.valid()
        && runtime.wgcReleaseRing[1].inUse && runtime.wgcReleaseRing[1].frame.valid()
        && runtime.wgcFramesReleased == releasedBeforeTimeout;
    valid = valid && fullRingTimeoutNoEarlyClose;

    // 3. Reset recovery: resetGraphics must force-clear stuck inUse slots and
    // reset all queries before dropping the context/device, leaving no stale
    // slot to wedge future frames.
    const unsigned long long releasedBeforeReset = runtime.wgcFramesReleased;
    runtime.resetGraphics();
    bool resetClearedStaleSlots = true;
    for (const auto& slot : runtime.wgcReleaseRing) {
      if (slot.inUse || slot.frame.valid() || slot.query) resetClearedStaleSlots = false;
    }
    resetClearedStaleSlots = resetClearedStaleSlots && runtime.wgcFramesReleased > releasedBeforeReset;
    valid = valid && resetClearedStaleSlots;

    const bool closedOnlyAfterQuery = retainedBeforePoll && releasedCleanly;
    if (!valid) {
      error("wgc-release probe failed: stagedFirst=" + std::to_string(stagedFirst)
          + " retainedBeforePoll=" + std::to_string(retainedBeforePoll)
          + " releasedCleanly=" + std::to_string(releasedCleanly)
          + " copyVerified=" + std::to_string(copyVerified)
          + " stagedCandidate=" + std::to_string(stagedCandidate)
          + " fullRingTimeoutNoEarlyClose=" + std::to_string(fullRingTimeoutNoEarlyClose)
          + " resetClearedStaleSlots=" + std::to_string(resetClearedStaleSlots)
          + " timeouts=" + std::to_string(runtime.wgcReleaseTimeouts));
      return false;
    }
    std::cout << "wgc-release-probe PASS ringSlots=2 poolCapacity=3 ringCannotStarvePool=1"
        << " staged=1 noPresentRelease=" << (releasedWithoutPresent ? 1 : 0)
        << " closedOnlyAfterQuery=" << (closedOnlyAfterQuery ? 1 : 0)
        << " copyVerified=" << (copyVerified ? 1 : 0)
        << " fullRingTimeoutNoEarlyClose=" << (fullRingTimeoutNoEarlyClose ? 1 : 0)
        << " resetClearedStaleSlots=" << (resetClearedStaleSlots ? 1 : 0)
        << " maxRingHeld=" << runtime.maxRingHeld
        << " timeouts=" << runtime.wgcReleaseTimeouts
        << std::endl;
    return true;
  } catch (const hresult_error& e) {
    error("wgc-release probe failed (HRESULT " + formatHex(e.code().value) + "): " + to_string(e.message()));
    return false;
  } catch (const std::exception& e) {
    error(std::string("wgc-release probe failed: ") + e.what());
    return false;
  }
}

// Headless direct-sample probe: pins the flag parser/precedence/default and
// argv/env paths, the RcasDirectPS crop mapping against the copy path on a
// synthetic WGC-like texture (non-zero origins, edges, odd sizes), the WGC
// hold/release ordering of the staged-direct ring slot, the SRV/crop fallback
// path, and that the flag-off path still copies. WARP only; no capture session
// or window is created.
bool nativeDirectSampleProbe() {
  const bool savedDirectSample = g_directSample;
  struct RestoreDirectSample {
    bool& target;
    bool value;
    ~RestoreDirectSample() { target = value; }
  } restoreDirectSample{g_directSample, savedDirectSample};
  try {
    bool valid = true;

    // ------------------------------------------------ flag parser/precedence
    bool enabled = true;
    valid = parseDirectSample("0", enabled) && !enabled;
    valid = valid && parseDirectSample("1", enabled) && enabled;
    valid = valid && !parseDirectSample("2", enabled) && !parseDirectSample("", enabled)
        && !parseDirectSample("true", enabled) && !parseDirectSample("01", enabled)
        && !parseDirectSample(" 1", enabled) && !parseDirectSample("1 ", enabled)
        && !parseDirectSample("1\n", enabled);
    const DirectSampleChoice dsDefaults = directSampleChoice("", false, "", false);
    valid = valid && dsDefaults.valid && !dsDefaults.enabled && std::string(dsDefaults.source) == "default";
    const DirectSampleChoice dsCliWins = directSampleChoice("1", true, "0", true);
    valid = valid && dsCliWins.valid && dsCliWins.enabled && std::string(dsCliWins.source) == "cli";
    const DirectSampleChoice dsEnvOnly = directSampleChoice("", false, "1", true);
    valid = valid && dsEnvOnly.valid && dsEnvOnly.enabled && std::string(dsEnvOnly.source) == "env";
    const DirectSampleChoice dsBadCli = directSampleChoice("2", true, "1", true);
    valid = valid && !dsBadCli.valid && !dsBadCli.enabled && std::string(dsBadCli.source) == "cli";
    const DirectSampleChoice dsBadEnv = directSampleChoice("", false, "bogus", true);
    valid = valid && !dsBadEnv.valid && !dsBadEnv.enabled && std::string(dsBadEnv.source) == "env";
    valid = valid && std::string(directSampleWarningText(true))
            == "--direct-sample expects 0|1; using the default 0"
        && std::string(directSampleWarningText(false))
            == "ARC_POWER_DIRECT_SAMPLE expects 0|1; using the default 0";
    {
      wchar_t arg0[] = L"ArcPower.ScreenSharpen";
      wchar_t argBare[] = L"--direct-sample";
      wchar_t* argvBare[] = {arg0, argBare};
      std::string value;
      bool present = false;
      parseDirectSampleArguments(2, argvBare, value, present);
      const DirectSampleChoice bareChoice = directSampleChoice(value, present, "", false);
      valid = valid && present && value == "1" && bareChoice.valid && bareChoice.enabled
          && std::string(bareChoice.source) == "cli";

      wchar_t argZero[] = L"--direct-sample=0";
      wchar_t argEnv[] = L"--direct-sample=1";
      wchar_t* argvCliOverEnv[] = {arg0, argEnv};
      std::string cliValue;
      bool cliPresent = false;
      parseDirectSampleArguments(2, argvCliOverEnv, cliValue, cliPresent);
      valid = valid && cliPresent && cliValue == "1"
          && directSampleChoice(cliValue, cliPresent, "0", true).enabled;

      wchar_t argEmpty[] = L"--direct-sample=";
      wchar_t* argvEmpty[] = {arg0, argEmpty};
      std::string emptyValue;
      bool emptyPresent = false;
      parseDirectSampleArguments(2, argvEmpty, emptyValue, emptyPresent);
      const DirectSampleChoice emptyChoice = directSampleChoice(emptyValue, emptyPresent, "1", true);
      valid = valid && emptyPresent && emptyValue.empty() && !emptyChoice.valid && !emptyChoice.enabled
          && std::string(emptyChoice.source) == "cli";

      wchar_t argUnknown[] = L"--direct-samplex=1";
      wchar_t* argvUnknown[] = {arg0, argUnknown};
      std::string unknownValue;
      bool unknownPresent = false;
      parseDirectSampleArguments(2, argvUnknown, unknownValue, unknownPresent);
      valid = valid && !unknownPresent && unknownValue.empty();

      wchar_t* argvLastWins[] = {arg0, argBare, argZero};
      std::string lastValue;
      bool lastPresent = false;
      parseDirectSampleArguments(3, argvLastWins, lastValue, lastPresent);
      valid = valid && lastPresent && lastValue == "0"
          && !directSampleChoice(lastValue, lastPresent, "1", true).enabled;
    }
    // Real environment read and restore.
    const auto readDirectEnv = []() {
      wchar_t value[16]{};
      const DWORD length = GetEnvironmentVariableW(L"ARC_POWER_DIRECT_SAMPLE", value, static_cast<DWORD>(std::size(value)));
      if (!length || length >= std::size(value)) return std::string();
      std::string narrow;
      for (DWORD index = 0; index < length; ++index) {
        if (value[index] > 127) return std::string();
        narrow.push_back(static_cast<char>(value[index]));
      }
      return narrow;
    };
    wchar_t savedEnv[16]{};
    const DWORD savedEnvLength = GetEnvironmentVariableW(L"ARC_POWER_DIRECT_SAMPLE", savedEnv,
        static_cast<DWORD>(std::size(savedEnv)));
    SetEnvironmentVariableW(L"ARC_POWER_DIRECT_SAMPLE", L"1");
    const std::string envText = readDirectEnv();
    const DirectSampleChoice envChoice = directSampleChoice("", false, envText, !envText.empty());
    valid = valid && envText == "1" && envChoice.valid && envChoice.enabled
        && std::string(envChoice.source) == "env"
        && !directSampleChoice("0", true, envText, true).enabled;
    SetEnvironmentVariableW(L"ARC_POWER_DIRECT_SAMPLE", L"2");
    const std::string badEnvText = readDirectEnv();
    valid = valid && !directSampleChoice("", false, badEnvText, !badEnvText.empty()).valid;
    if (savedEnvLength && savedEnvLength < std::size(savedEnv))
      SetEnvironmentVariableW(L"ARC_POWER_DIRECT_SAMPLE", savedEnv);
    else
      SetEnvironmentVariableW(L"ARC_POWER_DIRECT_SAMPLE", nullptr);

    // Reporting stays byte-identical off, appends directSample=1 only when on.
    const std::string baseSuffix = presenterTuningSuffix(2, true, false, PresentCadence::Source);
    valid = valid && baseSuffix == " latency=2 waitable=true newestOnly=0 cadence=source buffers=2"
        && presenterTuningSuffix(2, true, false, PresentCadence::Source, 2, 2, "compositor", nullptr, true)
            == " latency=2 waitable=true newestOnly=0 cadence=source buffers=2 directSample=1"
        && presenterTuningSuffix(2, true, false, PresentCadence::Tick, 2, 2, "compositor", nullptr, true)
            == " latency=2 waitable=true newestOnly=0 cadence=tick buffers=2 minTicks=2 clock=compositor directSample=1";

    // ------------------------------------------------ synthetic crop validation
    D3D11_TEXTURE2D_DESC syntheticDesc{};
    syntheticDesc.Width = 16; syntheticDesc.Height = 10; syntheticDesc.Format = DXGI_FORMAT_B8G8R8A8_UNORM;
    valid = valid && directCropValid(syntheticDesc, 3, 2, 7, 5)
        && !directCropValid(syntheticDesc, 12, 8, 7, 5)
        && !directCropValid(syntheticDesc, 3, 2, 14, 5)
        && !directCropValid(syntheticDesc, 0, 0, 0, 5)
        && !directCropValid(syntheticDesc, 0, 0, 17, 5);

    // ------------------------------------------------ WARP shader crop parity
    std::wstring fsrPath;
    if (!resolveFsrShaderPath(fsrPath)) return false;
    const D3D_FEATURE_LEVEL levels[] = {D3D_FEATURE_LEVEL_11_0};
    ComPtr<ID3D11Device> device;
    ComPtr<ID3D11DeviceContext> context;
    D3D_FEATURE_LEVEL level{};
    HRESULT hr = D3D11CreateDevice(nullptr, D3D_DRIVER_TYPE_WARP, nullptr, D3D11_CREATE_DEVICE_BGRA_SUPPORT,
        levels, 1, D3D11_SDK_VERSION, &device, &level, &context);
    if (FAILED(hr)) throw std::runtime_error("WARP device creation failed (" + formatHex(hr) + ")");
    const auto check = [](HRESULT result, const char* message) {
      if (FAILED(result)) throw std::runtime_error(std::string(message) + " (" + formatHex(result) + ")");
    };
    const UINT fsrFlags = D3DCOMPILE_OPTIMIZATION_LEVEL3 | D3DCOMPILE_ENABLE_STRICTNESS;
    const auto compileFsr = [&](const char* entry, const char* profile) {
      ComPtr<ID3DBlob> blob, diagnostics;
      const HRESULT result = D3DCompileFromFile(fsrPath.c_str(), nullptr, D3D_COMPILE_STANDARD_FILE_INCLUDE,
          entry, profile, fsrFlags, 0, &blob, &diagnostics);
      if (FAILED(result)) {
        std::string detail;
        if (diagnostics && diagnostics->GetBufferPointer() && diagnostics->GetBufferSize()) {
          detail.assign(static_cast<const char*>(diagnostics->GetBufferPointer()), diagnostics->GetBufferSize());
        }
        throw std::runtime_error("compile " + std::string(entry) + " failed" + (detail.empty() ? "" : ": " + detail));
      }
      return blob;
    };
    const ComPtr<ID3DBlob> vsBlob = compileFsr("VS", "vs_5_0");
    const ComPtr<ID3DBlob> rcasPsBlob = compileFsr("RcasPS", "ps_5_0");
    const ComPtr<ID3DBlob> rcasDirectPsBlob = compileFsr("RcasDirectPS", "ps_5_0");
    ComPtr<ID3D11VertexShader> fsrVs;
    ComPtr<ID3D11PixelShader> rcasPs, rcasDirectPs;
    check(device->CreateVertexShader(vsBlob->GetBufferPointer(), vsBlob->GetBufferSize(), nullptr, &fsrVs),
        "create FSR VS failed");
    check(device->CreatePixelShader(rcasPsBlob->GetBufferPointer(), rcasPsBlob->GetBufferSize(), nullptr, &rcasPs),
        "create RcasPS failed");
    check(device->CreatePixelShader(rcasDirectPsBlob->GetBufferPointer(), rcasDirectPsBlob->GetBufferSize(), nullptr, &rcasDirectPs),
        "create RcasDirectPS failed");
    ComPtr<ID3D11Buffer> constants;
    D3D11_BUFFER_DESC cb{}; cb.ByteWidth = 96; cb.Usage = D3D11_USAGE_DEFAULT; cb.BindFlags = D3D11_BIND_CONSTANT_BUFFER;
    check(device->CreateBuffer(&cb, nullptr, &constants), "create constant buffer failed");
    ComPtr<ID3D11RasterizerState> rasterizer;
    D3D11_RASTERIZER_DESC rasterDesc{}; rasterDesc.FillMode = D3D11_FILL_SOLID;
    rasterDesc.CullMode = D3D11_CULL_NONE; rasterDesc.DepthClipEnable = TRUE;
    check(device->CreateRasterizerState(&rasterDesc, &rasterizer), "create rasterizer failed");

    const auto patternPixel = [](UINT x, UINT y, uint8_t* bgra) {
      bgra[0] = static_cast<uint8_t>((x * 37u + y * 71u + 13u) % 200u + 30u);
      bgra[1] = static_cast<uint8_t>((x * 17u + y * 53u + 71u) % 200u + 30u);
      bgra[2] = static_cast<uint8_t>((x * 91u + y * 29u + 41u) % 200u + 30u);
      bgra[3] = 255;
    };
    const auto createBgraSource = [&](UINT width, UINT height, D3D11_BIND_FLAG bindFlags) {
      std::vector<uint8_t> bytes(static_cast<size_t>(width) * height * 4);
      for (UINT y = 0; y < height; ++y) {
        for (UINT x = 0; x < width; ++x) patternPixel(x, y, &bytes[(static_cast<size_t>(y) * width + x) * 4]);
      }
      D3D11_TEXTURE2D_DESC desc{}; desc.Width = width; desc.Height = height; desc.MipLevels = 1; desc.ArraySize = 1;
      desc.Format = DXGI_FORMAT_B8G8R8A8_UNORM; desc.SampleDesc.Count = 1; desc.Usage = D3D11_USAGE_DEFAULT;
      desc.BindFlags = bindFlags;
      ComPtr<ID3D11Texture2D> texture;
      D3D11_SUBRESOURCE_DATA initial{}; initial.pSysMem = bytes.data(); initial.SysMemPitch = width * 4;
      check(device->CreateTexture2D(&desc, &initial, &texture), "create synthetic BGRA8 texture failed");
      return texture;
    };
    const auto createBgraTarget = [&](UINT width, UINT height) {
      D3D11_TEXTURE2D_DESC desc{}; desc.Width = width; desc.Height = height; desc.MipLevels = 1; desc.ArraySize = 1;
      desc.Format = DXGI_FORMAT_B8G8R8A8_UNORM; desc.SampleDesc.Count = 1; desc.Usage = D3D11_USAGE_DEFAULT;
      desc.BindFlags = D3D11_BIND_RENDER_TARGET;
      ComPtr<ID3D11Texture2D> texture;
      ComPtr<ID3D11RenderTargetView> rtv;
      check(device->CreateTexture2D(&desc, nullptr, &texture), "create BGRA8 target failed");
      check(device->CreateRenderTargetView(texture.Get(), nullptr, &rtv), "create BGRA8 target RTV failed");
      return std::pair<ComPtr<ID3D11Texture2D>, ComPtr<ID3D11RenderTargetView>>{texture, rtv};
    };
    const auto readBgra = [&](ID3D11Texture2D* source, UINT width, UINT height) {
      D3D11_TEXTURE2D_DESC desc{}; source->GetDesc(&desc);
      desc.Usage = D3D11_USAGE_STAGING; desc.BindFlags = 0; desc.CPUAccessFlags = D3D11_CPU_ACCESS_READ; desc.MiscFlags = 0;
      ComPtr<ID3D11Texture2D> staging;
      check(device->CreateTexture2D(&desc, nullptr, &staging), "create BGRA8 staging failed");
      context->CopyResource(staging.Get(), source);
      D3D11_MAPPED_SUBRESOURCE mapped{};
      check(context->Map(staging.Get(), 0, D3D11_MAP_READ, 0, &mapped), "map BGRA8 readback failed");
      std::vector<uint8_t> bytes(static_cast<size_t>(width) * height * 4);
      for (UINT y = 0; y < height; ++y) {
        const auto* row = static_cast<const uint8_t*>(mapped.pData) + static_cast<size_t>(y) * mapped.RowPitch;
        std::memcpy(bytes.data() + static_cast<size_t>(y) * width * 4, row, static_cast<size_t>(width) * 4);
      }
      context->Unmap(staging.Get(), 0);
      return bytes;
    };
    const auto runPs = [&](ID3D11PixelShader* pixelShader, ID3D11ShaderResourceView* input,
        ID3D11RenderTargetView* outputView, const uint32_t* params, UINT outWidth, UINT outHeight) {
      context->UpdateSubresource(constants.Get(), 0, nullptr, params, 0, 0);
      D3D11_VIEWPORT viewport{0.0f, 0.0f, static_cast<float>(outWidth), static_cast<float>(outHeight), 0.0f, 1.0f};
      context->RSSetState(rasterizer.Get()); context->RSSetViewports(1, &viewport);
      context->OMSetRenderTargets(1, &outputView, nullptr);
      context->VSSetShader(fsrVs.Get(), nullptr, 0); context->PSSetShader(pixelShader, nullptr, 0);
      context->PSSetConstantBuffers(0, 1, constants.GetAddressOf());
      context->PSSetShaderResources(0, 1, &input);
      context->IASetInputLayout(nullptr); context->IASetPrimitiveTopology(D3D11_PRIMITIVE_TOPOLOGY_TRIANGLELIST);
      context->Draw(3, 0);
      ID3D11ShaderResourceView* nullView = nullptr; context->PSSetShaderResources(0, 1, &nullView);
    };

    struct CropCase { UINT frameW, frameH, cropW, cropH, x, y; };
    const CropCase cropCases[] = {
        {13, 9, 7, 5, 0, 0},   // top-left
        {13, 9, 7, 5, 0, 4},   // left/bottom
        {13, 9, 7, 5, 6, 0},   // top/right
        {13, 9, 7, 5, 6, 4},   // bottom-right
        {13, 9, 7, 5, 3, 2},   // interior non-zero origin
        {13, 9, 13, 9, 0, 0},  // full frame
        {16, 10, 15, 9, 1, 1},
        {67, 41, 64, 39, 2, 1},
        {7, 5, 7, 1, 0, 2},    // single row
        {7, 5, 1, 5, 3, 0},    // single column
        {9, 9, 5, 5, 2, 2}};
    int cropCaseCount = 0;
    int maxDirectCropDelta = 0;
    for (const CropCase& crop : cropCases) {
      const ComPtr<ID3D11Texture2D> frameTexture = createBgraSource(crop.frameW, crop.frameH, D3D11_BIND_SHADER_RESOURCE);
      ComPtr<ID3D11ShaderResourceView> frameSrv;
      check(device->CreateShaderResourceView(frameTexture.Get(), nullptr, &frameSrv), "create frame SRV failed");
      const ComPtr<ID3D11Texture2D> cropTexture = createBgraSource(crop.cropW, crop.cropH, D3D11_BIND_SHADER_RESOURCE);
      D3D11_BOX box{crop.x, crop.y, 0, crop.x + crop.cropW, crop.y + crop.cropH, 1};
      context->CopySubresourceRegion(cropTexture.Get(), 0, 0, 0, 0, frameTexture.Get(), 0, &box);
      ComPtr<ID3D11ShaderResourceView> cropSrv;
      check(device->CreateShaderResourceView(cropTexture.Get(), nullptr, &cropSrv), "create crop SRV failed");
      uint32_t copyParams[24]{};
      buildFsrRcasConstants(copyParams, 50);
      uint32_t directParams[24]{};
      buildFsrRcasConstants(directParams, 50);
      directParams[20] = crop.x; directParams[21] = crop.y;
      directParams[22] = crop.cropW; directParams[23] = crop.cropH;
      const auto copyTarget = createBgraTarget(crop.cropW, crop.cropH);
      const auto directTarget = createBgraTarget(crop.cropW, crop.cropH);
      runPs(rcasPs.Get(), cropSrv.Get(), copyTarget.second.Get(), copyParams, crop.cropW, crop.cropH);
      runPs(rcasDirectPs.Get(), frameSrv.Get(), directTarget.second.Get(), directParams, crop.cropW, crop.cropH);
      const auto copyBytes = readBgra(copyTarget.first.Get(), crop.cropW, crop.cropH);
      const auto directBytes = readBgra(directTarget.first.Get(), crop.cropW, crop.cropH);
      for (size_t index = 0; index < copyBytes.size(); ++index) {
        if (index % 4 == 3 && directBytes[index] != 255)
          throw std::runtime_error("direct RCAS alpha is not 255 at byte " + std::to_string(index));
        const int delta = std::abs(static_cast<int>(directBytes[index]) - static_cast<int>(copyBytes[index]));
        maxDirectCropDelta = (std::max)(maxDirectCropDelta, delta);
        if (delta != 0) {
          throw std::runtime_error("direct RCAS crop mismatch at " + std::to_string(crop.frameW) + "x"
              + std::to_string(crop.frameH) + " crop " + std::to_string(crop.x) + "," + std::to_string(crop.y)
              + " " + std::to_string(crop.cropW) + "x" + std::to_string(crop.cropH)
              + " byte " + std::to_string(index) + " delta " + std::to_string(delta));
        }
      }
      ++cropCaseCount;
    }

    // ------------------------------------------------ Runtime hold/release/fallback
    Runtime runtime;
    runtime.device = device;
    runtime.context = context;
    const auto makeFrame = [&](UINT width, UINT height, long long timestamp, bool srvBindable) {
      WindowCapture::Frame frame;
      frame.texture = createBgraSource(width, height, srvBindable ? D3D11_BIND_SHADER_RESOURCE : static_cast<D3D11_BIND_FLAG>(0));
      frame.width = width; frame.height = height; frame.timestamp100ns = timestamp;
      return frame;
    };
    g_directSample = true;
    runtime.probeStallWgcRelease = false;

    // 1. Valid direct stage keeps the WGC frame staged with no crop copy.
    WindowCapture::Frame directFrame = makeFrame(16, 10, 420, true);
    const bool stagedDirect = runtime.stageCapturedFrame(std::move(directFrame), 3, 2, 7, 5, true);
    int stagedSlot = runtime.stagedDirectSlot;
    bool validDirectStage = stagedDirect && stagedSlot >= 0 && stagedSlot < static_cast<int>(Runtime::kWgcReleaseSlots)
        && runtime.wgcReleaseRing[stagedSlot].inUse && !runtime.wgcReleaseRing[stagedSlot].submitted
        && runtime.wgcReleaseRing[stagedSlot].frame.valid() && runtime.wgcReleaseRing[stagedSlot].srv
        && !runtime.cropTexture && !runtime.cropSrv
        && runtime.wgcFramesReleased == 0 && runtime.stagedFrameTimestamp100ns == 420
        && runtime.maxRingHeld == 1;
    runtime.pollWgcReleases();
    const bool stagedNotReleased = stagedSlot >= 0 && runtime.wgcReleaseRing[stagedSlot].inUse
        && runtime.wgcReleaseRing[stagedSlot].frame.valid() && runtime.wgcFramesReleased == 0;

    // 2. The render query is ended by completeStagedDirectRender; while the
    // query is pending the frame stays held, and only a completed query frees it.
    runtime.probeStallWgcRelease = true;
    const bool completedDirect = runtime.completeStagedDirectRender();
    const bool submittedSlotState = completedDirect && runtime.stagedDirectSlot == -1 && stagedSlot >= 0
        && runtime.wgcReleaseRing[stagedSlot].inUse && runtime.wgcReleaseRing[stagedSlot].submitted
        && runtime.wgcReleaseRing[stagedSlot].frame.valid() && runtime.wgcFramesReleased == 0;
    runtime.pollWgcReleases();
    const bool heldWhileQueryPending = submittedSlotState && runtime.wgcReleaseRing[stagedSlot].inUse
        && runtime.wgcReleaseRing[stagedSlot].frame.valid() && runtime.wgcFramesReleased == 0;
    runtime.probeStallWgcRelease = false;
    bool releasedAfterQuery = false;
    const auto releaseDeadline = std::chrono::steady_clock::now() + std::chrono::milliseconds(1000);
    while (std::chrono::steady_clock::now() < releaseDeadline) {
      runtime.pollWgcReleases();
      if (!runtime.wgcReleaseRing[stagedSlot].inUse) { releasedAfterQuery = true; break; }
      std::this_thread::yield();
    }
    releasedAfterQuery = releasedAfterQuery && !runtime.wgcReleaseRing[stagedSlot].frame.valid()
        && !runtime.wgcReleaseRing[stagedSlot].srv && runtime.wgcFramesReleased == 1;

    // 3. Replacing an unrendered staged frame releases it without GPU work.
    WindowCapture::Frame replaceA = makeFrame(16, 10, 500, true);
    WindowCapture::Frame replaceB = makeFrame(16, 10, 501, true);
    const unsigned long long releasedBeforeReplace = runtime.wgcFramesReleased;
    const bool stagedA = runtime.stageCapturedFrame(std::move(replaceA), 0, 0, 16, 10, true);
    const int replaceSlot = runtime.stagedDirectSlot;
    const bool stagedB = runtime.stageCapturedFrame(std::move(replaceB), 1, 1, 14, 8, true);
    const bool replacedStaged = stagedA && stagedB
        && runtime.stagedDirectSlot >= 0 && runtime.stagedDirectSlot < static_cast<int>(Runtime::kWgcReleaseSlots)
        && runtime.wgcFramesReleased == releasedBeforeReplace + 1
        && runtime.wgcReleaseRing[runtime.stagedDirectSlot].frame.timestamp100ns == 501
        && runtime.stagedFrameTimestamp100ns == 501
        && runtime.wgcReleaseInUseCount() == 1
        && replaceSlot >= 0;
    if (runtime.stagedDirectSlot >= 0) {
      runtime.completeStagedDirectRender();
      const auto drainDeadline = std::chrono::steady_clock::now() + std::chrono::milliseconds(1000);
      while (std::chrono::steady_clock::now() < drainDeadline && runtime.hasPendingWgcRelease()) {
        runtime.pollWgcReleases();
        std::this_thread::yield();
      }
    }

    // 4. SRV-unavailable texture falls back to the copy path with a warning.
    runtime.directSampleFallbackReported = false;
    const unsigned long long fallbacksBefore = runtime.directSampleFallbacks;
    WindowCapture::Frame noSrv = makeFrame(16, 10, 520, false);
    const bool fallbackStaged = runtime.stageCapturedFrame(std::move(noSrv), 3, 2, 7, 5, true);
    bool fallbackCopyVerified = false;
    if (fallbackStaged && runtime.cropTexture) {
      D3D11_TEXTURE2D_DESC cropDesc{};
      runtime.cropTexture->GetDesc(&cropDesc);
      fallbackCopyVerified = cropDesc.Width == 7 && cropDesc.Height == 5
          && runtime.sourceWidth == 7 && runtime.sourceHeight == 5
          && runtime.stagedFrameTimestamp100ns == 520;
      if (fallbackCopyVerified) {
        cropDesc.Usage = D3D11_USAGE_STAGING; cropDesc.BindFlags = 0;
        cropDesc.CPUAccessFlags = D3D11_CPU_ACCESS_READ; cropDesc.MiscFlags = 0;
        ComPtr<ID3D11Texture2D> staging;
        check(device->CreateTexture2D(&cropDesc, nullptr, &staging), "create fallback crop staging failed");
        context->CopyResource(staging.Get(), runtime.cropTexture.Get());
        D3D11_MAPPED_SUBRESOURCE mapped{};
        check(context->Map(staging.Get(), 0, D3D11_MAP_READ, 0, &mapped), "map fallback crop failed");
        for (UINT y = 0; y < 5 && fallbackCopyVerified; ++y) {
          const auto* row = static_cast<const uint8_t*>(mapped.pData) + static_cast<size_t>(y) * mapped.RowPitch;
          for (UINT x = 0; x < 7; ++x) {
            uint8_t expected[4];
            patternPixel(x + 3, y + 2, expected);
            if (std::memcmp(row + x * 4, expected, 4) != 0) { fallbackCopyVerified = false; break; }
          }
        }
        context->Unmap(staging.Get(), 0);
      }
    }
    const bool fallbackReportedOnce = runtime.directSampleFallbacks == fallbacksBefore + 1
        && runtime.directSampleFallbackReported && runtime.stagedDirectSlot == -1;
    const auto fallbackDrain = std::chrono::steady_clock::now() + std::chrono::milliseconds(1000);
    while (std::chrono::steady_clock::now() < fallbackDrain && runtime.hasPendingWgcRelease()) {
      runtime.pollWgcReleases();
      std::this_thread::yield();
    }

    // 5. Invalid crop for direct is rejected and falls back to copy validation
    // (which throws hresult_error as before); the staged slot is not left held.
    const unsigned long long fallbacksBeforeInvalid = runtime.directSampleFallbacks;
    const bool cleanBeforeInvalid = !runtime.hasPendingWgcRelease();
    WindowCapture::Frame invalidCrop = makeFrame(16, 10, 540, true);
    bool invalidCropThrew = false;
    try {
      runtime.stageCapturedFrame(std::move(invalidCrop), 12, 8, 7, 5, true);
    } catch (const hresult_error&) {
      invalidCropThrew = true;
    }
    const bool invalidCropRejected = cleanBeforeInvalid && invalidCropThrew
        && runtime.stagedDirectSlot == -1 && !runtime.hasPendingWgcRelease()
        && runtime.directSampleFallbacks == fallbacksBeforeInvalid + 1;

    // 6. Flag off keeps the original copy path even when called with the
    // DirectRcasPs route hint.
    g_directSample = false;
    runtime.directSampleFallbackReported = false;
    const unsigned long long fallbacksBeforeOff = runtime.directSampleFallbacks;
    WindowCapture::Frame flagOffFrame = makeFrame(16, 10, 560, true);
    const bool flagOffStaged = runtime.stageCapturedFrame(std::move(flagOffFrame), 3, 2, 7, 5, true);
    const bool flagOffCopy = flagOffStaged && runtime.stagedDirectSlot == -1
        && runtime.cropTexture && runtime.sourceWidth == 7 && runtime.sourceHeight == 5
        && runtime.directSampleFallbacks == fallbacksBeforeOff
        && runtime.wgcReleaseInUseCount() == 1
        && runtime.wgcReleaseRing[0].submitted && !runtime.wgcReleaseRing[0].srv
        && runtime.wgcReleaseRing[0].frame.valid();
    runtime.pollWgcReleases();
    const auto offDrain = std::chrono::steady_clock::now() + std::chrono::milliseconds(1000);
    while (std::chrono::steady_clock::now() < offDrain && runtime.hasPendingWgcRelease()) {
      runtime.pollWgcReleases();
      std::this_thread::yield();
    }
    const bool drained = !runtime.hasPendingWgcRelease();
    runtime.resetGraphics();

    valid = valid && validDirectStage && stagedNotReleased && completedDirect && submittedSlotState
        && heldWhileQueryPending && releasedAfterQuery && replacedStaged && fallbackStaged
        && fallbackCopyVerified && fallbackReportedOnce && invalidCropRejected && flagOffCopy && drained;
    if (!valid) {
      error("direct-sample probe failed: parse=" + std::to_string(valid)
          + " directStage=" + std::to_string(validDirectStage)
          + " stagedNotReleased=" + std::to_string(stagedNotReleased)
          + " completed=" + std::to_string(completedDirect)
          + " submitted=" + std::to_string(submittedSlotState)
          + " heldWhilePending=" + std::to_string(heldWhileQueryPending)
          + " releasedAfterQuery=" + std::to_string(releasedAfterQuery)
          + " replacedStaged=" + std::to_string(replacedStaged)
          + " fallbackStaged=" + std::to_string(fallbackStaged)
          + " fallbackCopyVerified=" + std::to_string(fallbackCopyVerified)
          + " fallbackReportedOnce=" + std::to_string(fallbackReportedOnce)
          + " invalidCropRejected=" + std::to_string(invalidCropRejected)
          + " flagOffCopy=" + std::to_string(flagOffCopy)
          + " drained=" + std::to_string(drained));
      return false;
    }
    std::cout << "direct-sample-probe PASS parse=0|1-cli-over-env-default warnings=exact"
        << " argv=bare|value|empty|unknown|last-wins env=read-restore"
        << " cropCases=" << cropCaseCount
        << " maxDirectCropDelta=" << maxDirectCropDelta
        << " edges=top-left-bottom-right-interior-full-single-row-column"
        << " hold=staged-until-render-query"
        << " replaceStaged=release-unrendered"
        << " fallback=srv-unavailable-copy"
        << " invalidCrop=rejected"
        << " flagOff=copy"
        << " directSampleSuffix=only-when-on"
        << std::endl;
    return true;
  } catch (const hresult_error& e) {
    error("direct-sample probe failed (HRESULT " + formatHex(e.code().value) + "): " + to_string(e.message()));
    return false;
  } catch (const std::exception& e) {
    error(std::string("direct-sample probe failed: ") + e.what());
    return false;
  }
}

// CPU-only probe: proves the newest-only drain renders the newest queued frame
// and counts every superseded one, with no capture device. The fake source is
// the smallest possible FrameType: an id plus valid()/close()/move.
struct ProbeCaptureFrame {
  int id{};
  bool open{};
  ProbeCaptureFrame() = default;
  explicit ProbeCaptureFrame(int value) : id(value), open(true) {}
  bool valid() const noexcept { return open; }
  void close() noexcept { open = false; }
  ProbeCaptureFrame(const ProbeCaptureFrame&) = delete;
  ProbeCaptureFrame& operator=(const ProbeCaptureFrame&) = delete;
  ProbeCaptureFrame(ProbeCaptureFrame&& other) noexcept
      : id(std::exchange(other.id, 0)), open(std::exchange(other.open, false)) {}
  ProbeCaptureFrame& operator=(ProbeCaptureFrame&& other) noexcept {
    if (this != &other) {
      close();
      id = std::exchange(other.id, 0);
      open = std::exchange(other.open, false);
    }
    return *this;
  }
};

bool nativeNewestFrameProbe() {
  const auto runDrain = [](const std::vector<int>& queued, bool newestOnly,
      unsigned long long& superseded) {
    size_t next = 0;
    auto fetch = [&]() -> ProbeCaptureFrame {
      if (next >= queued.size()) return ProbeCaptureFrame{};
      return ProbeCaptureFrame(queued[next++]);
    };
    return drainCapturedFrames<ProbeCaptureFrame>(fetch, 8, newestOnly, superseded);
  };

  // Newer frame queued behind an older one: keep the newest, count the older.
  unsigned long long superseded = 0;
  ProbeCaptureFrame newest = runDrain({1, 2}, true, superseded);
  bool valid = newest.valid() && newest.id == 2 && superseded == 1;
  // Three queued: two superseded, the third rendered.
  superseded = 0;
  newest = runDrain({1, 2, 3}, true, superseded);
  valid = valid && newest.valid() && newest.id == 3 && superseded == 2;
  // A single frame is never superseded.
  superseded = 0;
  newest = runDrain({7}, true, superseded);
  valid = valid && newest.valid() && newest.id == 7 && superseded == 0;
  // Lever off keeps today's bounded behaviour and counts nothing.
  superseded = 0;
  newest = runDrain({4, 5}, false, superseded);
  valid = valid && newest.valid() && newest.id == 5 && superseded == 0;
  // An empty queue keeps no frame and counts nothing.
  superseded = 0;
  newest = runDrain({}, true, superseded);
  valid = valid && !newest.valid() && superseded == 0;
  // The drain bound is capped at pool capacity + 1: a queued fifth frame is
  // left for the next drain, and only the survivor is extracted.
  {
    std::vector<int> queued{1, 2, 3, 4, 5};
    size_t next = 0;
    auto fetch = [&]() -> ProbeCaptureFrame {
      if (next >= queued.size()) return ProbeCaptureFrame{};
      return ProbeCaptureFrame(queued[next++]);
    };
    superseded = 0;
    ProbeCaptureFrame bounded = drainCapturedFrames<ProbeCaptureFrame>(fetch,
        WindowCapture::kFramePoolCapacity + 1, true, superseded);
    valid = valid && bounded.valid() && bounded.id == 4 && superseded == 3
        && WindowCapture::kFramePoolCapacity + 1 == 4;
  }
  // Raw drain ordering: on a content-size change, every old-pool frame is
  // closed BEFORE the pool is recreated, and no survivor is returned for that
  // tick (WGC Recreate discards existing frames).
  {
    struct RawSpec { int id; int width; int height; };
    struct RawProbeFrame {
      int id{};
      int width{};
      int height{};
      bool open{};
      int* live{};
      RawProbeFrame() = default;
      RawProbeFrame(int value, int w, int h, int* count)
          : id(value), width(w), height(h), open(true), live(count) { ++*live; }
      bool valid() const noexcept { return open; }
      void close() noexcept {
        if (open) { open = false; if (live) --*live; }
      }
      RawProbeFrame(const RawProbeFrame&) = delete;
      RawProbeFrame& operator=(const RawProbeFrame&) = delete;
      RawProbeFrame(RawProbeFrame&& other) noexcept
          : id(std::exchange(other.id, 0)), width(std::exchange(other.width, 0)),
            height(std::exchange(other.height, 0)), open(std::exchange(other.open, false)),
            live(std::exchange(other.live, nullptr)) {}
      RawProbeFrame& operator=(RawProbeFrame&& other) noexcept {
        if (this != &other) {
          close();
          id = std::exchange(other.id, 0);
          width = std::exchange(other.width, 0);
          height = std::exchange(other.height, 0);
          open = std::exchange(other.open, false);
          live = std::exchange(other.live, nullptr);
        }
        return *this;
      }
      ~RawProbeFrame() { close(); }
    };
    const auto runRaw = [&](std::vector<RawSpec> specs, SIZE lastSize,
        unsigned maxFrames, bool newestOnly, int& recreateLive, int& recreateCount,
        SIZE& outLast, unsigned long long& rawSuperseded, int& survivorId) {
      int live = 0;
      size_t next = 0;
      auto fetch = [&]() -> RawProbeFrame {
        if (next >= specs.size()) return RawProbeFrame{};
        const RawSpec spec = specs[next++];
        return RawProbeFrame(spec.id, spec.width, spec.height, &live);
      };
      auto readSize = [](RawProbeFrame& frame, SIZE& size) {
        if (!frame.open) return false;
        size = SIZE{frame.width, frame.height};
        return true;
      };
      RawProbeFrame latest;
      recreateLive = -1;
      recreateCount = 0;
      auto recreate = [&](const SIZE&) {
        recreateLive = live;
        ++recreateCount;
      };
      const RawFrameDrainResult result =
          drainRawCaptureFrames(maxFrames, newestOnly, lastSize, latest, fetch, readSize, recreate);
      rawSuperseded = result.superseded;
      outLast = lastSize;
      survivorId = latest.valid() ? latest.id : 0;
      const bool allClosed = live == (latest.valid() ? 1 : 0);
      latest.close();
      return result.recreated == (recreateCount > 0) && result.hasSurvivor == (survivorId != 0)
          && allClosed && live == 0;
    };
    int recreateLive = -1, recreateCount = 0, survivorId = 0;
    SIZE outLast{};
    unsigned long long rawSuperseded = 0;
    bool rawOk = runRaw({{1, 100, 100}, {2, 200, 200}}, SIZE{100, 100}, 4, true,
        recreateLive, recreateCount, outLast, rawSuperseded, survivorId);
    rawOk = rawOk && recreateCount == 1 && recreateLive == 0 && rawSuperseded == 1
        && survivorId == 0 && outLast.cx == 200 && outLast.cy == 200;
    rawOk = rawOk && runRaw({{3, 320, 180}}, SIZE{100, 100}, 4, true,
        recreateLive, recreateCount, outLast, rawSuperseded, survivorId)
        && recreateCount == 1 && recreateLive == 0 && rawSuperseded == 0 && survivorId == 0;
    rawOk = rawOk && runRaw({{4, 100, 100}, {5, 100, 100}}, SIZE{100, 100}, 4, true,
        recreateLive, recreateCount, outLast, rawSuperseded, survivorId)
        && recreateCount == 0 && rawSuperseded == 1 && survivorId == 5;
    valid = valid && rawOk;
  }
  // The counter is separate from abandoned: a capture-side discard never
  // touches present admission accounting.
  PresentPacing pacing;
  pacing.superseded = 2;
  valid = valid && pacing.abandoned == 0 && pacing.presented == 0;
  if (!valid) { error("newest-frame probe failed"); return false; }
  std::cout << "newest-frame-probe PASS queued=3 kept=3 superseded=2 defaultSuperseded=0 singleSuperseded=0 boundedDrain=4 rawRecreate=close-before" << std::endl;
  return true;
}

// CPU-only probe: the display-cadence decision table plus a synthetic tick
// sequence. It proves that a display tick with no new capture presents the
// already-rendered texture (a duplicate) and that the shader runs only for real
// captures, so renders stay fewer than presents. No device, capture session,
// window or input hook is created.
bool nativePresentCadenceProbe() {
  bool valid = cadenceAction(PresentCadence::Source, true, false) == CadenceAction::Render
      && cadenceAction(PresentCadence::Source, true, true) == CadenceAction::Render
      && cadenceAction(PresentCadence::Source, false, true) == CadenceAction::Wait
      && cadenceAction(PresentCadence::Source, false, false) == CadenceAction::Wait;
  valid = valid && cadenceAction(PresentCadence::Display, true, false) == CadenceAction::Render
      && cadenceAction(PresentCadence::Display, true, true) == CadenceAction::Render
      && cadenceAction(PresentCadence::Display, false, true) == CadenceAction::PresentDuplicate
      && cadenceAction(PresentCadence::Display, false, false) == CadenceAction::Wait;

  // 60 display ticks (60 Hz) against a 30 fps capture source, plus one burst of
  // three queued captures at tick 20. Each tick grants one presentation slot.
  struct SyntheticTick { unsigned queued; };
  std::vector<SyntheticTick> ticks(60, SyntheticTick{0});
  for (size_t index = 0; index < ticks.size(); index += 2) ticks[index] = SyntheticTick{1};
  ticks[20] = SyntheticTick{3};

  struct CadenceTally {
    unsigned long long ticks{}, renders{}, presents{}, duplicates{}, superseded{};
  };
  const auto runTicks = [&](PresentCadence setting) {
    CadenceTally tally;
    bool hasContent = false;
    for (const auto& tick : ticks) {
      ++tally.ticks;
      const CadenceAction action = cadenceAction(setting, tick.queued > 0, hasContent);
      if (action == CadenceAction::Render) {
        ++tally.renders;
        ++tally.presents;
        tally.superseded += tick.queued > 1 ? tick.queued - 1 : 0;
        hasContent = true;
      } else if (action == CadenceAction::PresentDuplicate) {
        ++tally.presents;
        ++tally.duplicates;
      }
    }
    return tally;
  };
  const CadenceTally display = runTicks(PresentCadence::Display);
  const CadenceTally source = runTicks(PresentCadence::Source);

  // display: one present per tick, a render only where a capture existed.
  valid = valid && display.ticks == 60 && display.renders == 30 && display.presents == 60
      && display.duplicates == 30 && display.superseded == 2;
  valid = valid && display.renders < display.presents
      && display.duplicates == display.presents - display.renders;
  // source: unchanged, one present per render, duplicates impossible.
  valid = valid && source.renders == 30 && source.presents == 30 && source.duplicates == 0
      && source.superseded == 2;
  // Shader cost stays proportional to real captures: identical render count.
  valid = valid && display.renders == source.renders;
  if (!valid) { error("present-cadence probe failed"); return false; }
  std::cout << "present-cadence-probe PASS ticks=" << display.ticks
      << " display(renders=" << display.renders << " presents=" << display.presents
      << " duplicatePresents=" << display.duplicates << " superseded=" << display.superseded << ")"
      << " source(renders=" << source.renders << " presents=" << source.presents
      << " duplicatePresents=" << source.duplicates << " superseded=" << source.superseded << ")"
      << std::endl;
  return true;
}

// CPU-only probe for the flag-gated tick planner: no device, compositor clock,
// capture session or window is created. Pins no-present-without-new-frame, at
// most one present per tick, min-ticks 1 and 2, never the same frame twice,
// incomplete-submission holds (a submitted render is presentable while its
// diagnostic GPU event query is pending), occlusion skip, stop/teardown skip,
// and the Windows 10 / missing dcomp API fallback.
bool nativeTickPlanProbe() {
  const auto base = [](bool newFrame, bool renderSubmitted, unsigned long long tick,
      bool hasLastPresent, unsigned long long lastPresentTick, unsigned minTicks) {
    TickPlanInputs inputs;
    inputs.newFrame = newFrame;
    inputs.renderSubmitted = renderSubmitted;
    inputs.renderQueryComplete = renderSubmitted;
    inputs.tick = tick;
    inputs.hasLastPresent = hasLastPresent;
    inputs.lastPresentTick = lastPresentTick;
    inputs.minTicks = minTicks;
    return inputs;
  };
  bool valid = true;
  // No new frame -> never present.
  TickPlanDecision decision = planTickPresent(base(false, true, 5, false, 0, 2));
  valid = valid && decision.action == TickPlanAction::Hold && std::string(decision.reason) == "no-new-frame";
  // At most one present per tick: a second decision at the same tick holds.
  decision = planTickPresent(base(true, true, 5, true, 5, 1));
  valid = valid && decision.action == TickPlanAction::Hold && std::string(decision.reason) == "same-tick";
  // min-ticks quantum 1 and 2.
  decision = planTickPresent(base(true, true, 5, true, 4, 1));
  valid = valid && decision.action == TickPlanAction::Present;
  decision = planTickPresent(base(true, true, 5, true, 4, 2));
  valid = valid && decision.action == TickPlanAction::Hold && std::string(decision.reason) == "min-ticks";
  decision = planTickPresent(base(true, true, 6, true, 4, 2));
  valid = valid && decision.action == TickPlanAction::Present;
  // Same frame is never presented twice.
  TickPlanInputs duplicate = base(true, true, 9, true, 4, 1);
  duplicate.frameAlreadyPresented = true;
  decision = planTickPresent(duplicate);
  valid = valid && decision.action == TickPlanAction::Hold && std::string(decision.reason) == "duplicate";
  // Incomplete/unsubmitted render -> never present a stale or unsubmitted frame.
  decision = planTickPresent(base(true, false, 9, false, 0, 1));
  valid = valid && decision.action == TickPlanAction::Hold && std::string(decision.reason) == "render-incomplete";
  // An unsubmitted render is held even if a stale diagnostic query is done.
  TickPlanInputs queryWithoutSubmit = base(true, false, 9, false, 0, 1);
  queryWithoutSubmit.renderQueryComplete = true;
  decision = planTickPresent(queryWithoutSubmit);
  valid = valid && decision.action == TickPlanAction::Hold && std::string(decision.reason) == "render-incomplete";
  // Amended completion rule (GPU-submitted ordering): a submitted+flushed
  // render is presentable while the diagnostic event query is still pending.
  TickPlanInputs queryPending = base(true, true, 9, false, 0, 1);
  queryPending.renderQueryComplete = false;
  decision = planTickPresent(queryPending);
  valid = valid && decision.action == TickPlanAction::Present;
  // Occlusion result is a skip, never a present and never a busy-spin present.
  TickPlanInputs occluded = base(true, true, 9, false, 0, 1);
  occluded.occluded = true;
  decision = planTickPresent(occluded);
  valid = valid && decision.action == TickPlanAction::Skip && std::string(decision.reason) == "occluded";
  // Stop/teardown is a skip.
  TickPlanInputs stopped = base(true, true, 9, false, 0, 1);
  stopped.stop = true;
  decision = planTickPresent(stopped);
  valid = valid && decision.action == TickPlanAction::Skip && std::string(decision.reason) == "stop";
  // Clock unavailable / Win10 / missing API -> hold and fall back to source.
  TickPlanInputs unavailable = base(true, true, 9, false, 0, 1);
  unavailable.clockAvailable = false;
  decision = planTickPresent(unavailable);
  valid = valid && decision.action == TickPlanAction::Hold && std::string(decision.reason) == "clock-unavailable";
  CompositorClockSupport support = tickClockSupport(19045, true);
  valid = valid && !support.supported && std::string(support.reason) == "windows-build";
  support = tickClockSupport(22000, true);
  valid = valid && support.supported && std::string(support.reason) == "ok";
  support = tickClockSupport(22631, false);
  valid = valid && !support.supported && std::string(support.reason) == "dcomp-api-missing";
  support = tickClockSupport(0, true);
  valid = valid && !support.supported && std::string(support.reason) == "windows-build";

  // Synthetic tick sequence: a fresh new frame every tick with min-ticks 2
  // presents every second tick and never repeats the same frame.
  unsigned presents = 0;
  bool hasLast = false;
  unsigned long long lastTick = 0;
  for (unsigned long long tick = 0; tick < 12; ++tick) {
    TickPlanInputs inputs = base(true, true, tick, hasLast, lastTick, 2);
    decision = planTickPresent(inputs);
    if (decision.action == TickPlanAction::Present) {
      ++presents;
      hasLast = true;
      lastTick = tick;
    }
  }
  valid = valid && presents == 6;

  // Phase/timing eligibility used by the live tick loops: wall-clock spacing
  // since the last present tick edge can grant an eligible edge even when an
  // intermediate tick edge was not observed (counter would say min-ticks), and
  // can hold an edge whose counter advanced but wall spacing is still short.
  TickPlanInputs spacingGrant = base(true, true, 5, true, 4, 2);
  spacingGrant.tickSpacingKnown = true;
  spacingGrant.tickSpacingOk = true;
  decision = planTickPresent(spacingGrant);
  valid = valid && decision.action == TickPlanAction::Present;
  TickPlanInputs spacingHold = base(true, true, 6, true, 4, 2);
  spacingHold.tickSpacingKnown = true;
  spacingHold.tickSpacingOk = false;
  decision = planTickPresent(spacingHold);
  valid = valid && decision.action == TickPlanAction::Hold && std::string(decision.reason) == "min-ticks";
  TickPlanInputs spacingSameTick = base(true, true, 4, true, 4, 1);
  spacingSameTick.tickSpacingKnown = true;
  spacingSameTick.tickSpacingOk = true;
  decision = planTickPresent(spacingSameTick);
  valid = valid && decision.action == TickPlanAction::Hold && std::string(decision.reason) == "same-tick";
  // Spacing never bypasses the stop / occluded / incomplete / duplicate rules.
  TickPlanInputs spacingIncomplete = base(true, false, 6, true, 4, 2);
  spacingIncomplete.tickSpacingKnown = true;
  spacingIncomplete.tickSpacingOk = true;
  decision = planTickPresent(spacingIncomplete);
  valid = valid && decision.action == TickPlanAction::Hold
      && std::string(decision.reason) == "render-incomplete";

  // Tick-loop ordering contract: a rendered ready frame (complete or in
  // flight) blocks render-ahead even when a newer capture is staged, and an
  // occluded display or empty staged slot blocks it too.
  valid = valid && tickReadyFrameHeld(true, true, true)
      && !tickReadyFrameHeld(true, true, false)
      && !tickReadyFrameHeld(false, true, true)
      && !tickReadyFrameHeld(true, false, true)
      && !tickMayRenderAhead(true, true, false)
      && tickMayRenderAhead(false, true, false)
      && !tickMayRenderAhead(false, false, false)
      && !tickMayRenderAhead(false, true, true);

  // Stateful tick-repeat model (pure, no device): 180 Hz compositor ticks,
  // ~90/s capture arrivals, minTicks=2, one ready frame and one staged slot.
  // Mirrors the product loop ordering: render-ahead never runs while a ready
  // frame is held, the tick edge plans without draining/rendering first, and a
  // present releases the ready frame/token so the latest staged capture renders
  // right after it. The old ordering (render every wait slice/tick edge over a
  // ready frame) would report overwrites and collapse presents.
  struct TickLoopModel {
    struct Ready {
      bool held{};
      unsigned long long serial{};
      double submittedAtMs{};   // render + flush submitted to the GPU
      double queryReadyAtMs{};  // diagnostic GPU event query completion
    };
    double tickMs{1000.0 / 180.0};
    double capturePeriodMs{11.0};
    double renderMs{0.8};
    // Live E33 GPU event query latency measured in r4 (~14 ms = 2.5T). It must
    // never gate Present under GPU-submitted ordering.
    double queryLatencyMs{14.0};
    double durationMs{6000.0};
    double nowMs{};
    unsigned long long tickIndex{};
    unsigned long long nextSerial{};
    Ready ready{};
    bool staged{};
    bool tokenHeld{};
    bool hasLastPresent{};
    unsigned long long lastPresentTick{};
    unsigned long long lastPresentedSerial{};
    unsigned long long renders{}, presents{}, superseded{}, duplicatePresents{};
    unsigned long long overwrites{}, incompleteSkips{}, subMinTicks{};
    unsigned long long queryPendingPresents{};
    unsigned long long minIntervalTicks{999};
    // Skip-reason accounting from the pure planner (same reasons as the live
    // INFO TICK_STATS line).
    unsigned long long holdMinTicks{}, holdRenderIncomplete{}, holdNoFrame{}, holdDuplicate{}, skipOccluded{};

    bool readyHeld() const {
      return tickReadyFrameHeld(ready.held, tokenHeld, ready.held);
    }
    void renderStaged() {
      if (!tickMayRenderAhead(readyHeld(), staged, false)) return;
      if (tokenHeld) { ++overwrites; return; }
      ready = Ready{true, ++nextSerial, nowMs + renderMs, nowMs + renderMs + queryLatencyMs};
      tokenHeld = true;
      staged = false;
      ++renders;
    }
    void onCapture() {
      if (staged) ++superseded;
      staged = true;
      renderStaged();
    }
    void noteReason(const TickPlanDecision& d) {
      if (std::strcmp(d.reason, "min-ticks") == 0) ++holdMinTicks;
      else if (std::strcmp(d.reason, "render-incomplete") == 0) ++holdRenderIncomplete;
      else if (std::strcmp(d.reason, "no-new-frame") == 0) ++holdNoFrame;
      else if (std::strcmp(d.reason, "duplicate") == 0) ++holdDuplicate;
      else if (std::strcmp(d.reason, "occluded") == 0) ++skipOccluded;
    }
    void onTick() {
      ++tickIndex;
      const bool held = readyHeld();
      const bool submitted = held && nowMs + 1e-9 >= ready.submittedAtMs;
      const bool queryComplete = held && nowMs + 1e-9 >= ready.queryReadyAtMs;
      TickPlanInputs in{};
      in.newFrame = held;
      in.renderSubmitted = submitted;
      in.renderQueryComplete = queryComplete;
      in.frameAlreadyPresented = held && ready.serial == lastPresentedSerial;
      in.tick = tickIndex;
      in.hasLastPresent = hasLastPresent;
      in.lastPresentTick = lastPresentTick;
      in.minTicks = 2;
      const TickPlanDecision d = planTickPresent(in);
      noteReason(d);
      if (d.action == TickPlanAction::Present) {
        if (hasLastPresent) {
          const unsigned long long interval = tickIndex - lastPresentTick;
          if (interval < minIntervalTicks) minIntervalTicks = interval;
          if (interval < 2) ++subMinTicks;
        }
        if (ready.serial == lastPresentedSerial) ++duplicatePresents;
        if (!queryComplete) ++queryPendingPresents;
        ++presents;
        hasLastPresent = true;
        lastPresentTick = tickIndex;
        lastPresentedSerial = ready.serial;
        ready = Ready{};
        tokenHeld = false;
        renderStaged();
      } else if (held && !submitted) {
        ++incompleteSkips;
        // Ready frame remains held; a staged capture must wait for it.
        if (staged && tickMayRenderAhead(true, true, false)) ++overwrites;
      }
    }
    void run(double seconds, double renderDurationMs) {
      renderMs = renderDurationMs;
      durationMs = seconds * 1000.0;
      double nextCapture = 0.5;
      double nextTick = tickMs;
      for (;;) {
        if (nextTick <= nextCapture) {
          if (nextTick > durationMs) break;
          nowMs = nextTick;
          onTick();
          nextTick += tickMs;
        } else {
          if (nextCapture > durationMs) break;
          nowMs = nextCapture;
          onCapture();
          nextCapture += capturePeriodMs;
        }
      }
    }
  };
  TickLoopModel cadence;
  cadence.run(6.0, 0.0);
  // 6 s at 180 Hz / minTicks 2 = 540 max presents (~90/s). With a 14 ms
  // (2.5T) GPU event query latency the old completed-query gate collapsed the
  // rate; GPU-submitted ordering still presents ~540/540 while the query is
  // pending, with no incomplete holds, duplicates or overwrites. (CPU
  // submission timing is exercised by the slow model below.)
  valid = valid && cadence.overwrites == 0 && cadence.duplicatePresents == 0
      && cadence.subMinTicks == 0 && cadence.minIntervalTicks >= 2
      && cadence.presents >= 510 && cadence.presents <= 540
      && cadence.holdRenderIncomplete == 0 && cadence.incompleteSkips == 0
      && cadence.queryPendingPresents > 400
      && cadence.renders >= cadence.presents
      && cadence.renders <= cadence.presents + 1
      && cadence.superseded < cadence.presents;
  // Slow CPU render submission (> one tick): unsubmitted ticks are skipped
  // without overwriting the held frame, and only submitted frames are presented.
  TickLoopModel slow;
  slow.run(6.0, 7.0);
  valid = valid && slow.overwrites == 0 && slow.duplicatePresents == 0
      && slow.subMinTicks == 0 && slow.minIntervalTicks >= 2
      && slow.incompleteSkips > 0 && slow.presents >= 300
      && slow.renders >= slow.presents && slow.renders <= slow.presents + 1;

  // Phase-timed tick model (pure, no device): 180 Hz ticks, ~90/s captures,
  // minTicks=2, and a post-present work stall (present + render-ahead + pump)
  // longer than one tick period, so the next tick edge passes while the loop is
  // outside the compositor wait and is NOT observed. This is the live
  // overlay-only regression: counting only observed tick edges stretched each
  // cycle to 3T (measured 67.16/s = 2.68T with clean counters). With the
  // phase-timed spacing the live tickDecision uses, the present stays on the
  // 2T grid (~90/s), never presents earlier than 2T - 1.0 ms, never duplicates
  // and never overwrites a ready frame. An occlusion window is skipped and
  // recovered without presenting incomplete work.
  struct TickPhaseModel {
    struct Ready {
      bool held{};
      unsigned long long serial{};
      double submittedAtMs{};
      double queryReadyAtMs{};
    };
    double tickMs{1000.0 / 180.0};
    double capturePeriodMs{11.0};
    // CPU render submission is instantaneous in the phase model so it isolates
    // the GPU query latency (14 ms); slow CPU submission is covered separately.
    double renderMs{0.0};
    double queryLatencyMs{14.0};
    double postPresentWorkMs{6.5};
    double occludedFromMs{-1.0}, occludedToMs{-1.0};
    double durationMs{6000.0};
    double nowMs{};
    double lastPresentEdgeMs{-1.0};
    double busyUntilMs{-1.0};
    double minPresentGapMs{1e9};
    unsigned long long nextSerial{};
    Ready ready{};
    bool staged{}, tokenHeld{}, hasLastPresent{};
    unsigned long long observedTickIndex{}, lastPresentTick{}, lastPresentedSerial{};
    unsigned long long renders{}, presents{}, superseded{}, duplicatePresents{};
    unsigned long long overwrites{}, subMinTicks{}, unobservedTicks{}, spacingGranted{};
    unsigned long long queryPendingPresents{};
    unsigned long long holdMinTicks{}, holdRenderIncomplete{}, holdNoFrame{}, holdDuplicate{}, skipOccluded{};

    bool occluded() const {
      return occludedFromMs >= 0.0 && nowMs >= occludedFromMs && nowMs < occludedToMs;
    }
    bool readyHeld() const { return tickReadyFrameHeld(ready.held, tokenHeld, ready.held); }
    void renderStaged() {
      if (!tickMayRenderAhead(readyHeld(), staged, occluded())) return;
      if (tokenHeld) { ++overwrites; return; }
      ready = Ready{true, ++nextSerial, nowMs + renderMs, nowMs + renderMs + queryLatencyMs};
      tokenHeld = true;
      staged = false;
      ++renders;
    }
    void onCapture() {
      if (staged) ++superseded;
      staged = true;
      renderStaged();
    }
    void onTick() {
      if (nowMs < busyUntilMs) { ++unobservedTicks; return; }
      // The observed tick counter only advances on edges the loop actually
      // waited for; under the stall every other edge is passed while busy.
      ++observedTickIndex;
      const bool held = readyHeld();
      const bool submitted = held && nowMs + 1e-9 >= ready.submittedAtMs;
      const bool queryComplete = held && nowMs + 1e-9 >= ready.queryReadyAtMs;
      const unsigned long long observedTick = observedTickIndex;
      TickPlanInputs in{};
      in.newFrame = held;
      in.renderSubmitted = submitted;
      in.renderQueryComplete = queryComplete;
      in.frameAlreadyPresented = held && ready.serial == lastPresentedSerial;
      in.tick = observedTick;
      in.hasLastPresent = hasLastPresent;
      in.lastPresentTick = lastPresentTick;
      in.minTicks = 2;
      in.occluded = occluded();
      if (hasLastPresent && lastPresentEdgeMs >= 0.0) {
        in.tickSpacingKnown = true;
        in.tickSpacingOk = nowMs - lastPresentEdgeMs >= 2 * tickMs - kTickSpacingSlackMs;
      }
      const TickPlanDecision d = planTickPresent(in);
      if (d.action == TickPlanAction::Present) {
        if (hasLastPresent) {
          const double gap = nowMs - lastPresentEdgeMs;
          if (gap < minPresentGapMs) minPresentGapMs = gap;
          if (gap < 2 * tickMs - 1.0) ++subMinTicks;
          if (observedTick < lastPresentTick + 2 && in.tickSpacingKnown && in.tickSpacingOk)
            ++spacingGranted;
        }
        if (ready.serial == lastPresentedSerial) ++duplicatePresents;
        if (!queryComplete) ++queryPendingPresents;
        ++presents;
        hasLastPresent = true;
        lastPresentTick = observedTick;
        lastPresentEdgeMs = nowMs;
        lastPresentedSerial = ready.serial;
        ready = Ready{};
        tokenHeld = false;
        // Present + render-ahead + message pump: work outside the clock wait.
        busyUntilMs = nowMs + postPresentWorkMs;
        renderStaged();
      } else {
        if (std::strcmp(d.reason, "min-ticks") == 0) ++holdMinTicks;
        else if (std::strcmp(d.reason, "render-incomplete") == 0) ++holdRenderIncomplete;
        else if (std::strcmp(d.reason, "no-new-frame") == 0) ++holdNoFrame;
        else if (std::strcmp(d.reason, "duplicate") == 0) ++holdDuplicate;
        else if (std::strcmp(d.reason, "occluded") == 0) ++skipOccluded;
        if (held && !submitted && staged && tickMayRenderAhead(true, true, false)) ++overwrites;
      }
    }
    void run(double seconds, double workMs, double occludedFrom = -1.0, double occludedTo = -1.0) {
      postPresentWorkMs = workMs;
      occludedFromMs = occludedFrom;
      occludedToMs = occludedTo;
      durationMs = seconds * 1000.0;
      double nextCapture = 0.5;
      double nextTick = tickMs;
      for (;;) {
        if (nextTick <= nextCapture) {
          if (nextTick > durationMs) break;
          nowMs = nextTick;
          onTick();
          nextTick += tickMs;
        } else {
          if (nextCapture > durationMs) break;
          nowMs = nextCapture;
          onCapture();
          nextCapture += capturePeriodMs;
        }
      }
    }
  };
  // Post-present work ~1.1T (6.5 ms at 180 Hz): every other tick edge passes
  // outside the wait. The fixed loop still presents 2T apart (~90/s), granted
  // by phase spacing rather than by the observed-edge counter.
  TickPhaseModel phaseStall;
  phaseStall.run(6.0, 6.5, 3000.0, 3120.0);
  valid = valid && phaseStall.overwrites == 0 && phaseStall.duplicatePresents == 0
      && phaseStall.subMinTicks == 0 && phaseStall.minPresentGapMs >= 2 * phaseStall.tickMs - 1.0
      && phaseStall.unobservedTicks > 100
      && phaseStall.spacingGranted > 400
      && phaseStall.presents >= 520 && phaseStall.presents <= 540
      && phaseStall.holdMinTicks == 0 && phaseStall.holdRenderIncomplete == 0
      && phaseStall.queryPendingPresents > 400
      && phaseStall.skipOccluded > 0
      && phaseStall.renders >= phaseStall.presents
      && phaseStall.renders <= phaseStall.presents + 2;
  // No stall: every tick edge is observed, min-ticks holds every second edge and
  // no phase grant is needed. Same ~90/s present rate.
  TickPhaseModel phaseFlat;
  phaseFlat.run(6.0, 1.0);
  valid = valid && phaseFlat.overwrites == 0 && phaseFlat.duplicatePresents == 0
      && phaseFlat.subMinTicks == 0 && phaseFlat.unobservedTicks == 0
      && phaseFlat.spacingGranted == 0
      && phaseFlat.holdMinTicks >= 500 && phaseFlat.holdRenderIncomplete == 0
      && phaseFlat.queryPendingPresents > 400
      && phaseFlat.holdMinTicks + phaseFlat.holdNoFrame + phaseFlat.holdRenderIncomplete
          == phaseFlat.observedTickIndex - phaseFlat.presents
      && phaseFlat.presents >= 530 && phaseFlat.presents <= 540
      && phaseFlat.renders >= phaseFlat.presents && phaseFlat.renders <= phaseFlat.presents + 1;

  if (!valid) {
    std::cerr << "tick-plan-probe detail cadence(presents=" << cadence.presents
        << " renders=" << cadence.renders << " minInt=" << cadence.minIntervalTicks
        << " dup=" << cadence.duplicatePresents << " ovw=" << cadence.overwrites
        << " sup=" << cadence.superseded << " minT=" << cadence.holdMinTicks
        << " noFrame=" << cadence.holdNoFrame << " incompl=" << cadence.incompleteSkips << ")"
        << " slow(presents=" << slow.presents << " renders=" << slow.renders
        << " incompl=" << slow.incompleteSkips << " minInt=" << slow.minIntervalTicks << ")"
        << " phaseStall(presents=" << phaseStall.presents << " renders=" << phaseStall.renders
        << " unobserved=" << phaseStall.unobservedTicks << " granted=" << phaseStall.spacingGranted
        << " minT=" << phaseStall.holdMinTicks << " incompl=" << phaseStall.holdRenderIncomplete
        << " noFrame=" << phaseStall.holdNoFrame << " occ=" << phaseStall.skipOccluded
        << " minGap=" << formatFixed(phaseStall.minPresentGapMs, 3) << " subMin=" << phaseStall.subMinTicks
        << " dup=" << phaseStall.duplicatePresents << " ovw=" << phaseStall.overwrites << ")"
        << " phaseFlat(presents=" << phaseFlat.presents << " renders=" << phaseFlat.renders
        << " unobserved=" << phaseFlat.unobservedTicks << " granted=" << phaseFlat.spacingGranted
        << " minT=" << phaseFlat.holdMinTicks << " noFrame=" << phaseFlat.holdNoFrame
        << " dup=" << phaseFlat.duplicatePresents << " ovw=" << phaseFlat.overwrites << ")"
        << std::endl;
    error("tick-plan probe failed"); return false;
  }
  std::cout << "tick-plan-probe PASS no-frame=hold one-per-tick=hold minTicks=1|2 same-frame=hold"
      << " incomplete=hold occluded=skip stop=skip clock-unavailable=hold"
      << " spacing=grant,hold,no-bypass"
      << " win10=fallback missing-api=fallback sequence=6/12"
      << " tickloop(presents=" << cadence.presents << "/540 renders=" << cadence.renders
      << " minIntervalTicks=" << cadence.minIntervalTicks
      << " duplicates=" << cadence.duplicatePresents
      << " overwrites=" << cadence.overwrites
      << " slowPresents=" << slow.presents << " slowIncompleteSkips=" << slow.incompleteSkips << ")"
      << " phase(presents=" << phaseStall.presents << "/540 unobservedTicks=" << phaseStall.unobservedTicks
      << " spacingGranted=" << phaseStall.spacingGranted
      << " holdMinTicks=" << phaseStall.holdMinTicks
      << " holdNoFrame=" << phaseStall.holdNoFrame
      << " skipOccluded=" << phaseStall.skipOccluded
      << " minPresentGapMs=" << formatFixed(phaseStall.minPresentGapMs, 3)
      << " duplicates=" << phaseStall.duplicatePresents
      << " overwrites=" << phaseStall.overwrites
      << " flatPresents=" << phaseFlat.presents
      << " flatHoldMinTicks=" << phaseFlat.holdMinTicks << ")"
      << std::endl;
  return true;
}

// Both overrides are short ASCII words; anything unreadable behaves as absent.
std::string environmentText(const wchar_t* name) {
  wchar_t value[16]{};
  const DWORD length = GetEnvironmentVariableW(name, value, static_cast<DWORD>(std::size(value)));
  if (!length || length >= std::size(value)) return {};
  std::string narrow;
  for (DWORD index = 0; index < length; ++index) {
    if (value[index] > 127) return {};
    narrow.push_back(static_cast<char>(value[index]));
  }
  return narrow;
}

// GPU priority specs can be comma-separated combinations longer than the
// 16-character fixed-buffer reader above (e.g. proc:realtime,rel:-7), so this
// diagnostic flag has its own bounded reader.
std::string gpuPriorityEnvironmentValue() {
  wchar_t value[128]{};
  const DWORD length = GetEnvironmentVariableW(L"ARC_POWER_GPU_PRIORITY", value, static_cast<DWORD>(std::size(value)));
  if (!length || length >= std::size(value)) return {};
  std::string narrow;
  for (DWORD index = 0; index < length; ++index) {
    if (value[index] > 127) return {};
    narrow.push_back(static_cast<char>(value[index]));
  }
  return narrow;
}

// Dedicated bounded reader so an overlong invalid scope value is still seen
// as present and warns/falls back to all instead of behaving as absent.
std::string gpuPriorityScopeEnvironmentValue() {
  wchar_t value[64]{};
  const DWORD length = GetEnvironmentVariableW(L"ARC_POWER_GPU_PRIORITY_SCOPE", value, static_cast<DWORD>(std::size(value)));
  if (!length) return {};
  std::string narrow;
  for (DWORD index = 0; index < length && index < std::size(value); ++index) {
    if (value[index] > 127) return {};
    narrow.push_back(static_cast<char>(value[index]));
  }
  if (length >= std::size(value)) narrow = std::string(length, '?');
  return narrow;
}

std::string presenterEnvironmentValue() { return environmentText(L"ARC_POWER_PRESENTER"); }
std::string captureEnvironmentValue() { return environmentText(L"ARC_POWER_CAPTURE"); }
std::string frameLatencyEnvironmentValue() { return environmentText(L"ARC_POWER_FRAME_LATENCY"); }
std::string newestOnlyEnvironmentValue() { return environmentText(L"ARC_POWER_NEWEST_ONLY"); }

// CPU-only probe: pins the selection table, the env/CLI precedence and the
// exact reporting lines without creating a device or a window.
bool nativePresenterSelectionProbe() {
  PresenterPreference preference{PresenterPreference::Legacy};
  bool valid = parsePresenterPreference("auto", preference) && preference == PresenterPreference::Auto;
  valid = valid && parsePresenterPreference("flip", preference) && preference == PresenterPreference::Flip;
  valid = valid && parsePresenterPreference("legacy", preference) && preference == PresenterPreference::Legacy;
  valid = valid && !parsePresenterPreference("", preference) && !parsePresenterPreference("FLIP", preference)
      && !parsePresenterPreference("auto ", preference);

  const PresenterChoice cliWins = presenterChoice("flip", true, "legacy", true);
  valid = valid && cliWins.valid && cliWins.preference == PresenterPreference::Flip
      && std::string(cliWins.source) == "cli";
  const PresenterChoice envOnly = presenterChoice("", false, "legacy", true);
  valid = valid && envOnly.valid && envOnly.preference == PresenterPreference::Legacy
      && std::string(envOnly.source) == "env";
  const PresenterChoice defaults = presenterChoice("", false, "", false);
  valid = valid && defaults.valid && defaults.preference == PresenterPreference::Auto
      && std::string(defaults.source) == "default";
  valid = valid && !presenterChoice("bogus", true, "flip", true).valid;
  const PresenterChoice badEnv = presenterChoice("", false, "bogus", true);
  valid = valid && !badEnv.valid && badEnv.preference == PresenterPreference::Auto;
  // Environment flip is rejected: an inherited environment cannot select the
  // diagnostic presenter.
  const PresenterChoice envFlip = presenterChoice("", false, "flip", true);
  valid = valid && !envFlip.valid && envFlip.preference == PresenterPreference::Auto;

  // The real environment read is exercised and restored around the probe.
  wchar_t saved[16]{};
  const DWORD savedLength = GetEnvironmentVariableW(L"ARC_POWER_PRESENTER", saved, static_cast<DWORD>(std::size(saved)));
  SetEnvironmentVariableW(L"ARC_POWER_PRESENTER", L"legacy");
  const std::string envText = presenterEnvironmentValue();
  valid = valid && envText == "legacy";
  const PresenterChoice envChoice = presenterChoice("", false, envText, !envText.empty());
  valid = valid && envChoice.preference == PresenterPreference::Legacy && std::string(envChoice.source) == "env";
  valid = valid && presenterChoice("flip", true, envText, true).preference == PresenterPreference::Flip;
  // The same real read with flip must be rejected, not honoured.
  SetEnvironmentVariableW(L"ARC_POWER_PRESENTER", L"flip");
  const std::string envFlipText = presenterEnvironmentValue();
  const PresenterChoice envFlipChoice = presenterChoice("", false, envFlipText, !envFlipText.empty());
  valid = valid && envFlipText == "flip" && !envFlipChoice.valid
      && envFlipChoice.preference == PresenterPreference::Auto;
  if (savedLength && savedLength < std::size(saved)) SetEnvironmentVariableW(L"ARC_POWER_PRESENTER", saved);
  else SetEnvironmentVariableW(L"ARC_POWER_PRESENTER", nullptr);

  const PresenterDecision legacy = decidePresenter(PresenterPreference::Legacy, S_OK, kPresenterReasonCreate);
  valid = valid && legacy.path == PresenterPath::Legacy && !legacy.fallback && !legacy.fatal
      && std::string(legacy.reason) == kPresenterReasonRequested;
  // auto resolves to the shipped legacy presenter and never attempts flip, even
  // if a flip HRESULT is supplied.
  const PresenterDecision autoLegacy = decidePresenter(PresenterPreference::Auto, S_OK, kPresenterReasonCreate);
  valid = valid && autoLegacy.path == PresenterPath::Legacy && !autoLegacy.fallback && !autoLegacy.fatal
      && std::string(autoLegacy.reason) == kPresenterReasonAutoLegacy;
  const PresenterDecision autoAfterFlipFailure =
      decidePresenter(PresenterPreference::Auto, E_FAIL, kPresenterReasonLatency);
  valid = valid && autoAfterFlipFailure.path == PresenterPath::Legacy && !autoAfterFlipFailure.fallback
      && !autoAfterFlipFailure.fatal && std::string(autoAfterFlipFailure.reason) == kPresenterReasonAutoLegacy;
  // Only an explicit flip request may attempt the diagnostic presenter.
  valid = valid && !presenterRequiresFlip(PresenterPreference::Auto)
      && !presenterRequiresFlip(PresenterPreference::Legacy)
      && presenterRequiresFlip(PresenterPreference::Flip);
  const PresenterDecision flipFatal = decidePresenter(PresenterPreference::Flip, E_FAIL, kPresenterReasonLatency);
  valid = valid && flipFatal.path == PresenterPath::Flip && !flipFatal.fallback && flipFatal.fatal
      && std::string(flipFatal.reason) == kPresenterReasonLatency;
  // Device-lost is a flip failure like any other; explicit flips are fatal and
  // auto never reaches flip at all.
  valid = valid && decidePresenter(PresenterPreference::Flip, DXGI_ERROR_DEVICE_REMOVED, kPresenterReasonCreate).fatal;

  // ------------------------------------------------ capture-route override
  CapturePreference capturePreference{CapturePreference::Dda};
  valid = valid && parseCapturePreference("auto", capturePreference) && capturePreference == CapturePreference::Auto;
  valid = valid && parseCapturePreference("wgc", capturePreference) && capturePreference == CapturePreference::Wgc;
  valid = valid && parseCapturePreference("dda", capturePreference) && capturePreference == CapturePreference::Dda;
  valid = valid && !parseCapturePreference("", capturePreference) && !parseCapturePreference("WGC", capturePreference)
      && !parseCapturePreference("wgc ", capturePreference) && !parseCapturePreference("desktop", capturePreference);

  const CaptureChoice captureCliWins = captureChoice("dda", true, "wgc", true);
  valid = valid && captureCliWins.valid && captureCliWins.preference == CapturePreference::Dda
      && std::string(captureCliWins.source) == "cli";
  const CaptureChoice captureEnvOnly = captureChoice("", false, "dda", true);
  valid = valid && captureEnvOnly.valid && captureEnvOnly.preference == CapturePreference::Dda
      && std::string(captureEnvOnly.source) == "env";
  const CaptureChoice captureDefaults = captureChoice("", false, "", false);
  valid = valid && captureDefaults.valid && captureDefaults.preference == CapturePreference::Auto
      && std::string(captureDefaults.source) == "default";
  // Unknown values are never fatal: they warn and behave as auto.
  const CaptureChoice captureBadCli = captureChoice("bogus", true, "dda", true);
  valid = valid && !captureBadCli.valid && captureBadCli.preference == CapturePreference::Auto;
  const CaptureChoice captureBadEnv = captureChoice("", false, "bogus", true);
  valid = valid && !captureBadEnv.valid && captureBadEnv.preference == CapturePreference::Auto;

  // The real environment read is exercised and restored around the probe.
  wchar_t savedCapture[16]{};
  const DWORD savedCaptureLength = GetEnvironmentVariableW(L"ARC_POWER_CAPTURE", savedCapture,
      static_cast<DWORD>(std::size(savedCapture)));
  SetEnvironmentVariableW(L"ARC_POWER_CAPTURE", L"dda");
  const std::string captureEnvText = captureEnvironmentValue();
  valid = valid && captureEnvText == "dda";
  const CaptureChoice captureEnvChoice = captureChoice("", false, captureEnvText, !captureEnvText.empty());
  valid = valid && captureEnvChoice.preference == CapturePreference::Dda && std::string(captureEnvChoice.source) == "env";
  valid = valid && captureChoice("wgc", true, captureEnvText, true).preference == CapturePreference::Wgc;
  if (savedCaptureLength && savedCaptureLength < std::size(savedCapture))
    SetEnvironmentVariableW(L"ARC_POWER_CAPTURE", savedCapture);
  else SetEnvironmentVariableW(L"ARC_POWER_CAPTURE", nullptr);

  const CaptureDecision captureScaleAuto = decideCapture(CapturePreference::Auto, CaptureContext::ScaleWindow);
  valid = valid && captureScaleAuto.route == CaptureRoute::Wgc && !captureScaleAuto.fallback
      && std::string(captureScaleAuto.reason) == kCaptureReasonAutoScale;
  const CaptureDecision captureScaleWgc = decideCapture(CapturePreference::Wgc, CaptureContext::ScaleWindow);
  valid = valid && captureScaleWgc.route == CaptureRoute::Wgc && !captureScaleWgc.fallback;
  // Desktop Duplication is refused for SCALE: the resolver hands back window
  // capture, flags the request and says why. The warning text is pinned exactly.
  const CaptureDecision captureScaleDda = decideCapture(CapturePreference::Dda, CaptureContext::ScaleWindow);
  valid = valid && captureScaleDda.route == CaptureRoute::Wgc && captureScaleDda.fallback
      && captureScaleDda.requested == CapturePreference::Dda
      && std::string(captureScaleDda.reason) == kCaptureReasonScaleDdaRefused;
  const char* const scaleRefusal = captureRefusalWarning(captureScaleDda);
  valid = valid && scaleRefusal != nullptr
      && std::string(scaleRefusal) ==
          "CAPTURE requested=dda applied=wgc reason=scale-desktop-duplication-refused; "
          "Desktop Duplication is disabled for window scaling because it starves the game's "
          "presentation path and has reproduced a GPU crash on Intel Arc; window capture will be used instead";
  valid = valid && captureRefusalWarning(captureScaleAuto) == nullptr;
  // The legacy SET route is unchanged: dda is still the default and still honoured.
  const CaptureDecision captureSetDda = decideCapture(CapturePreference::Dda, CaptureContext::LegacySet);
  valid = valid && captureSetDda.route == CaptureRoute::Dda && !captureSetDda.fallback
      && std::string(captureSetDda.reason) == kCaptureReasonLegacyDefault
      && captureRefusalWarning(captureSetDda) == nullptr;
  const CaptureDecision captureSetAuto = decideCapture(CapturePreference::Auto, CaptureContext::LegacySet);
  valid = valid && captureSetAuto.route == CaptureRoute::Dda && !captureSetAuto.fallback
      && std::string(captureSetAuto.reason) == kCaptureReasonLegacyDefault;
  // The one unsupported combination: window capture has no legacy SET route.
  const CaptureDecision captureSetFallback = decideCapture(CapturePreference::Wgc, CaptureContext::LegacySet);
  valid = valid && captureSetFallback.route == CaptureRoute::Dda && captureSetFallback.fallback
      && captureSetFallback.requested == CapturePreference::Wgc
      && std::string(captureSetFallback.reason) == kCaptureReasonLegacyFallback;

  // Both --capture values are accepted and reported without a device: the flag
  // text goes through the same parser, choice and decision wmain uses.
  std::string reportedWgc, reportedDda;
  for (const wchar_t* flag : {L"--capture=wgc", L"--capture=dda"}) {
    std::wstring_view flagValue;
    std::string requested;
    if (probeValue(std::wstring_view(flag), L"--capture=", flagValue))
      requested.assign(flagValue.begin(), flagValue.end());
    const CaptureChoice cli = captureChoice(requested, true, "", false);
    const CaptureDecision decision = decideCapture(cli.preference, CaptureContext::ScaleWindow);
    const std::string line = presenterReportLine(PresenterPath::Flip, "flip-discard-hwnd", S_OK, decision);
    const std::string expected = requested == "dda"
        ? std::string(kPresenterFlipLine) + " capture=wgc captureRequested=dda"
              " captureReason=scale-desktop-duplication-refused"
        : std::string(kPresenterFlipLine) + " capture=wgc";
    valid = valid && cli.valid && line == expected;
    (requested == "dda" ? reportedDda : reportedWgc) = line;
  }
  valid = valid && !reportedWgc.empty() && !reportedDda.empty();

  valid = valid && presenterReportLine(PresenterPath::Flip, "", S_OK, captureScaleWgc)
      == std::string(kPresenterFlipLine) + " capture=wgc";
  valid = valid && presenterReportLine(PresenterPath::Legacy, kPresenterReasonCreate,
      static_cast<HRESULT>(0x887A0004L), captureScaleDda)
      == "INFO PRESENTER path=legacy-composition reason=flip-create-failed hr=0x887A0004"
         " capture=wgc captureRequested=dda captureReason=scale-desktop-duplication-refused";
  valid = valid && presenterReportLine(PresenterPath::Legacy, kPresenterReasonCreate,
      static_cast<HRESULT>(0x887A0004L), captureSetFallback)
      == "INFO PRESENTER path=legacy-composition reason=flip-create-failed hr=0x887A0004 capture=dda"
         " captureRequested=wgc captureReason=legacy-set-has-no-window-capture";

  // Overlay-only starts no capture, so its label is capture=none (never wgc).
  const CaptureDecision overlayNone{CaptureRoute::None, CapturePreference::Auto, kCaptureReasonRequested, false};
  valid = valid && std::string(captureRouteName(overlayNone.route)) == "none";
  valid = valid && presenterReportLine(PresenterPath::Legacy, kPresenterReasonAutoLegacy, S_OK, overlayNone)
      == "INFO PRESENTER path=legacy-composition reason=auto-legacy-default hr=0x00000000 capture=none";

  // An incompatible --capture request is rejected, not relabelled.
  const char* overlayWgc = probeCaptureRejection(true, false, CapturePreference::Wgc);
  const char* overlayDda = probeCaptureRejection(true, false, CapturePreference::Dda);
  const char* captureDda = probeCaptureRejection(false, true, CapturePreference::Dda);
  valid = valid && probeCaptureRejection(true, false, CapturePreference::Auto) == nullptr
      && probeCaptureRejection(false, true, CapturePreference::Auto) == nullptr
      && probeCaptureRejection(false, true, CapturePreference::Wgc) == nullptr
      && overlayWgc != nullptr && std::string(overlayWgc) == "capture-unavailable-overlay-only"
      && overlayDda != nullptr && std::string(overlayDda) == "capture-unavailable-overlay-only"
      && captureDda != nullptr && std::string(captureDda) == "capture-dda-not-supported-by-probe";

  // ------------------------------------------------ presenter tuning flags
  int latency = 0;
  valid = valid && parseFrameLatency("1", latency) && latency == 1;
  valid = valid && parseFrameLatency("2", latency) && latency == 2;
  valid = valid && !parseFrameLatency("0", latency) && !parseFrameLatency("3", latency)
      && !parseFrameLatency("", latency) && !parseFrameLatency("2 ", latency);
  const FrameLatencyChoice latencyDefaults = frameLatencyChoice("", false, "", false);
  valid = valid && latencyDefaults.valid && latencyDefaults.latency == 2
      && std::string(latencyDefaults.source) == "default";
  const FrameLatencyChoice latencyCliWins = frameLatencyChoice("1", true, "2", true);
  valid = valid && latencyCliWins.valid && latencyCliWins.latency == 1
      && std::string(latencyCliWins.source) == "cli";
  const FrameLatencyChoice latencyEnvOnly = frameLatencyChoice("", false, "1", true);
  valid = valid && latencyEnvOnly.valid && latencyEnvOnly.latency == 1
      && std::string(latencyEnvOnly.source) == "env";
  // An invalid value warns and falls back to the default; the env never wins
  // over a CLI value.
  const FrameLatencyChoice latencyBadCli = frameLatencyChoice("3", true, "1", true);
  valid = valid && !latencyBadCli.valid && latencyBadCli.latency == 2;
  const FrameLatencyChoice latencyBadEnv = frameLatencyChoice("", false, "3", true);
  valid = valid && !latencyBadEnv.valid && latencyBadEnv.latency == 2;
  valid = valid && std::string(frameLatencyWarningText(true)) == "--frame-latency expects 1|2; using the default 2"
      && std::string(frameLatencyWarningText(false)) == "ARC_POWER_FRAME_LATENCY expects 1|2; using the default 2";

  bool newestOnly = false;
  valid = valid && parseNewestOnly("0", newestOnly) && !newestOnly;
  valid = valid && parseNewestOnly("1", newestOnly) && newestOnly;
  valid = valid && !parseNewestOnly("2", newestOnly) && !parseNewestOnly("", newestOnly);
  const NewestOnlyChoice newestDefaults = newestOnlyChoice("", false, "", false);
  valid = valid && newestDefaults.valid && !newestDefaults.newestOnly
      && std::string(newestDefaults.source) == "default";
  const NewestOnlyChoice newestCliWins = newestOnlyChoice("1", true, "0", true);
  valid = valid && newestCliWins.valid && newestCliWins.newestOnly
      && std::string(newestCliWins.source) == "cli";
  const NewestOnlyChoice newestEnvOnly = newestOnlyChoice("", false, "1", true);
  valid = valid && newestEnvOnly.valid && newestEnvOnly.newestOnly
      && std::string(newestEnvOnly.source) == "env";
  const NewestOnlyChoice newestBadCli = newestOnlyChoice("2", true, "1", true);
  valid = valid && !newestBadCli.valid && !newestBadCli.newestOnly;
  const NewestOnlyChoice newestBadEnv = newestOnlyChoice("", false, "2", true);
  valid = valid && !newestBadEnv.valid && !newestBadEnv.newestOnly;
  valid = valid && std::string(newestOnlyWarningText(true)) == "--newest-only expects 0|1; using the default 0"
      && std::string(newestOnlyWarningText(false)) == "ARC_POWER_NEWEST_ONLY expects 0|1; using the default 0";

  // --present-cadence: both values accepted, defaults to source, invalid warns
  // and falls back, and the environment can never beat a CLI value.
  PresentCadence cadence = PresentCadence::Display;
  valid = valid && parsePresentCadence("source", cadence) && cadence == PresentCadence::Source;
  valid = valid && parsePresentCadence("display", cadence) && cadence == PresentCadence::Display;
  valid = valid && parsePresentCadence("tick", cadence) && cadence == PresentCadence::Tick;
  valid = valid && !parsePresentCadence("", cadence) && !parsePresentCadence("Display", cadence)
      && !parsePresentCadence("source ", cadence) && !parsePresentCadence("tick ", cadence)
      && !parsePresentCadence("both", cadence);
  const PresentCadenceChoice cadenceDefaults = presentCadenceChoice("", false, "", false);
  valid = valid && cadenceDefaults.valid && cadenceDefaults.cadence == PresentCadence::Source
      && std::string(cadenceDefaults.source) == "default";
  const PresentCadenceChoice cadenceCliWins = presentCadenceChoice("display", true, "source", true);
  valid = valid && cadenceCliWins.valid && cadenceCliWins.cadence == PresentCadence::Display
      && std::string(cadenceCliWins.source) == "cli";
  const PresentCadenceChoice cadenceEnvOnly = presentCadenceChoice("", false, "display", true);
  valid = valid && cadenceEnvOnly.valid && cadenceEnvOnly.cadence == PresentCadence::Display
      && std::string(cadenceEnvOnly.source) == "env";
  const PresentCadenceChoice cadenceBadCli = presentCadenceChoice("both", true, "display", true);
  valid = valid && !cadenceBadCli.valid && cadenceBadCli.cadence == PresentCadence::Source;
  const PresentCadenceChoice cadenceBadEnv = presentCadenceChoice("", false, "both", true);
  valid = valid && !cadenceBadEnv.valid && cadenceBadEnv.cadence == PresentCadence::Source;
  valid = valid && std::string(presentCadenceWarningText(true))
          == "--present-cadence expects source|display|tick; using the default source"
      && std::string(presentCadenceWarningText(false))
          == "ARC_POWER_PRESENT_CADENCE expects source|display|tick; using the default source";
  valid = valid && std::string(presentCadenceName(PresentCadence::Source)) == "source"
      && std::string(presentCadenceName(PresentCadence::Display)) == "display"
      && std::string(presentCadenceName(PresentCadence::Tick)) == "tick";

  // --present-min-ticks=<1|2>: default 2 for tick mode, CLI > env > default,
  // invalid warns and keeps 2.
  int minTicks = 0;
  valid = valid && parsePresentMinTicks("1", minTicks) && minTicks == 1
      && parsePresentMinTicks("2", minTicks) && minTicks == 2
      && !parsePresentMinTicks("0", minTicks) && !parsePresentMinTicks("3", minTicks)
      && !parsePresentMinTicks("", minTicks) && !parsePresentMinTicks(" 2", minTicks);
  const PresentMinTicksChoice minTicksDefaults = presentMinTicksChoice("", false, "", false);
  valid = valid && minTicksDefaults.valid && minTicksDefaults.minTicks == 2
      && std::string(minTicksDefaults.source) == "default";
  const PresentMinTicksChoice minTicksCli = presentMinTicksChoice("1", true, "2", true);
  valid = valid && minTicksCli.valid && minTicksCli.minTicks == 1
      && std::string(minTicksCli.source) == "cli";
  const PresentMinTicksChoice minTicksEnv = presentMinTicksChoice("", false, "1", true);
  valid = valid && minTicksEnv.valid && minTicksEnv.minTicks == 1
      && std::string(minTicksEnv.source) == "env";
  const PresentMinTicksChoice minTicksBadCli = presentMinTicksChoice("3", true, "1", true);
  valid = valid && !minTicksBadCli.valid && minTicksBadCli.minTicks == 2;
  const PresentMinTicksChoice minTicksBadEnv = presentMinTicksChoice("", false, "3", true);
  valid = valid && !minTicksBadEnv.valid && minTicksBadEnv.minTicks == 2;
  valid = valid && std::string(presentMinTicksWarningText(true))
          == "--present-min-ticks expects 1|2; using the default 2"
      && std::string(presentMinTicksWarningText(false))
          == "ARC_POWER_PRESENT_MIN_TICKS expects 1|2; using the default 2";

  // The real environment reads are exercised and restored around the probe.
  wchar_t savedLatency[16]{};
  const DWORD savedLatencyLength = GetEnvironmentVariableW(L"ARC_POWER_FRAME_LATENCY", savedLatency,
      static_cast<DWORD>(std::size(savedLatency)));
  SetEnvironmentVariableW(L"ARC_POWER_FRAME_LATENCY", L"1");
  const std::string frameLatencyEnvText = frameLatencyEnvironmentValue();
  valid = valid && frameLatencyEnvText == "1";
  const FrameLatencyChoice frameLatencyEnvChoice = frameLatencyChoice("", false, frameLatencyEnvText, true);
  valid = valid && frameLatencyEnvChoice.latency == 1 && std::string(frameLatencyEnvChoice.source) == "env";
  valid = valid && frameLatencyChoice("2", true, frameLatencyEnvText, true).latency == 2;
  if (savedLatencyLength && savedLatencyLength < std::size(savedLatency))
    SetEnvironmentVariableW(L"ARC_POWER_FRAME_LATENCY", savedLatency);
  else SetEnvironmentVariableW(L"ARC_POWER_FRAME_LATENCY", nullptr);

  wchar_t savedNewest[16]{};
  const DWORD savedNewestLength = GetEnvironmentVariableW(L"ARC_POWER_NEWEST_ONLY", savedNewest,
      static_cast<DWORD>(std::size(savedNewest)));
  SetEnvironmentVariableW(L"ARC_POWER_NEWEST_ONLY", L"1");
  const std::string newestEnvText = newestOnlyEnvironmentValue();
  valid = valid && newestEnvText == "1";
  const NewestOnlyChoice newestEnvChoice = newestOnlyChoice("", false, newestEnvText, true);
  valid = valid && newestEnvChoice.newestOnly && std::string(newestEnvChoice.source) == "env";
  valid = valid && !newestOnlyChoice("0", true, newestEnvText, true).newestOnly;
  if (savedNewestLength && savedNewestLength < std::size(savedNewest))
    SetEnvironmentVariableW(L"ARC_POWER_NEWEST_ONLY", savedNewest);
  else SetEnvironmentVariableW(L"ARC_POWER_NEWEST_ONLY", nullptr);

  wchar_t savedCadence[16]{};
  const DWORD savedCadenceLength = GetEnvironmentVariableW(L"ARC_POWER_PRESENT_CADENCE", savedCadence,
      static_cast<DWORD>(std::size(savedCadence)));
  SetEnvironmentVariableW(L"ARC_POWER_PRESENT_CADENCE", L"display");
  const std::string cadenceEnvText = environmentText(L"ARC_POWER_PRESENT_CADENCE");
  valid = valid && cadenceEnvText == "display";
  const PresentCadenceChoice cadenceEnvChoice = presentCadenceChoice("", false, cadenceEnvText, !cadenceEnvText.empty());
  valid = valid && cadenceEnvChoice.cadence == PresentCadence::Display
      && std::string(cadenceEnvChoice.source) == "env";
  valid = valid && presentCadenceChoice("source", true, cadenceEnvText, true).cadence == PresentCadence::Source;
  SetEnvironmentVariableW(L"ARC_POWER_PRESENT_CADENCE", L"tick");
  const std::string cadenceTickEnvText = environmentText(L"ARC_POWER_PRESENT_CADENCE");
  const PresentCadenceChoice cadenceTickEnvChoice = presentCadenceChoice("", false, cadenceTickEnvText, !cadenceTickEnvText.empty());
  valid = valid && cadenceTickEnvText == "tick" && cadenceTickEnvChoice.cadence == PresentCadence::Tick
      && presentCadenceChoice("display", true, cadenceTickEnvText, true).cadence == PresentCadence::Display;
  if (savedCadenceLength && savedCadenceLength < std::size(savedCadence))
    SetEnvironmentVariableW(L"ARC_POWER_PRESENT_CADENCE", savedCadence);
  else SetEnvironmentVariableW(L"ARC_POWER_PRESENT_CADENCE", nullptr);

  wchar_t savedMinTicks[16]{};
  const DWORD savedMinTicksLength = GetEnvironmentVariableW(L"ARC_POWER_PRESENT_MIN_TICKS", savedMinTicks,
      static_cast<DWORD>(std::size(savedMinTicks)));
  SetEnvironmentVariableW(L"ARC_POWER_PRESENT_MIN_TICKS", L"1");
  const std::string minTicksEnvText = environmentText(L"ARC_POWER_PRESENT_MIN_TICKS");
  const PresentMinTicksChoice minTicksEnvChoice = presentMinTicksChoice("", false, minTicksEnvText, !minTicksEnvText.empty());
  valid = valid && minTicksEnvText == "1" && minTicksEnvChoice.minTicks == 1
      && std::string(minTicksEnvChoice.source) == "env"
      && presentMinTicksChoice("2", true, minTicksEnvText, true).minTicks == 2;
  if (savedMinTicksLength && savedMinTicksLength < std::size(savedMinTicks))
    SetEnvironmentVariableW(L"ARC_POWER_PRESENT_MIN_TICKS", savedMinTicks);
  else SetEnvironmentVariableW(L"ARC_POWER_PRESENT_MIN_TICKS", nullptr);

  // Each flag is reflected in the INFO PRESENTER line with the exact shape.
  const std::string legacyTunedBase = presenterReportLine(PresenterPath::Legacy,
      kPresenterReasonRequested, S_OK, captureScaleWgc);
  valid = valid && legacyTunedBase + presenterTuningSuffix(2, true, false, PresentCadence::Source)
      == "INFO PRESENTER path=legacy-composition reason=legacy-requested hr=0x00000000 capture=wgc latency=2 waitable=true newestOnly=0 cadence=source buffers=2";
  valid = valid && legacyTunedBase + presenterTuningSuffix(1, true, false, PresentCadence::Source)
      == "INFO PRESENTER path=legacy-composition reason=legacy-requested hr=0x00000000 capture=wgc latency=1 waitable=true newestOnly=0 cadence=source buffers=2";
  valid = valid && legacyTunedBase + presenterTuningSuffix(2, true, true, PresentCadence::Source)
      == "INFO PRESENTER path=legacy-composition reason=legacy-requested hr=0x00000000 capture=wgc latency=2 waitable=true newestOnly=1 cadence=source buffers=2";
  // The cadence lever reports the resolved value on the same line, so the two
  // values are distinguishable from the log alone.
  valid = valid && legacyTunedBase + presenterTuningSuffix(2, true, false, PresentCadence::Display)
      == "INFO PRESENTER path=legacy-composition reason=legacy-requested hr=0x00000000 capture=wgc latency=2 waitable=true newestOnly=0 cadence=display buffers=2";
  valid = valid && legacyTunedBase + presenterTuningSuffix(2, true, false, PresentCadence::Source, 3)
      == "INFO PRESENTER path=legacy-composition reason=legacy-requested hr=0x00000000 capture=wgc latency=2 waitable=true newestOnly=0 cadence=source buffers=3";
  // Tick mode reports its resolved quantum and clock state; fallback reason
  // appears only when the clock API or build cannot run tick mode.
  valid = valid && legacyTunedBase + presenterTuningSuffix(2, true, false, PresentCadence::Tick, 2, 2, "compositor")
      == "INFO PRESENTER path=legacy-composition reason=legacy-requested hr=0x00000000 capture=wgc latency=2 waitable=true newestOnly=0 cadence=tick buffers=2 minTicks=2 clock=compositor";
  valid = valid && legacyTunedBase + presenterTuningSuffix(2, true, false, PresentCadence::Tick, 2, 1, "compositor")
      == "INFO PRESENTER path=legacy-composition reason=legacy-requested hr=0x00000000 capture=wgc latency=2 waitable=true newestOnly=0 cadence=tick buffers=2 minTicks=1 clock=compositor";
  valid = valid && legacyTunedBase + presenterTuningSuffix(2, true, false, PresentCadence::Tick, 2, 2, "unavailable", "windows-build")
      == "INFO PRESENTER path=legacy-composition reason=legacy-requested hr=0x00000000 capture=wgc latency=2 waitable=true newestOnly=0 cadence=tick buffers=2 minTicks=2 clock=unavailable fallback=windows-build";

  // --present-buffers=<2|3>: off-by-default diagnostic queue lever.
  int buffers = 0;
  valid = valid && parsePresentBuffers("2", buffers) && buffers == 2
      && parsePresentBuffers("3", buffers) && buffers == 3
      && !parsePresentBuffers("1", buffers) && !parsePresentBuffers("4", buffers)
      && !parsePresentBuffers("", buffers);
  const PresentBuffersChoice buffersDefaults = presentBuffersChoice("", false, "", false);
  valid = valid && buffersDefaults.valid && buffersDefaults.buffers == 2
      && std::string(buffersDefaults.source) == "default";
  const PresentBuffersChoice buffersCli = presentBuffersChoice("3", true, "2", true);
  valid = valid && buffersCli.valid && buffersCli.buffers == 3
      && std::string(buffersCli.source) == "cli";
  const PresentBuffersChoice buffersEnv = presentBuffersChoice("", false, "3", true);
  valid = valid && buffersEnv.valid && buffersEnv.buffers == 3
      && std::string(buffersEnv.source) == "env";
  const PresentBuffersChoice buffersBadCli = presentBuffersChoice("4", true, "3", true);
  valid = valid && !buffersBadCli.valid && buffersBadCli.buffers == 2;

  // --capture-interval-ms=<0..1000>: off-by-default diagnostic capture budget.
  unsigned interval = 0;
  valid = valid && parseCaptureIntervalMs("0", interval) && interval == 0
      && parseCaptureIntervalMs("1000", interval) && interval == 1000
      && parseCaptureIntervalMs("16", interval) && interval == 16
      && !parseCaptureIntervalMs("1001", interval) && !parseCaptureIntervalMs("", interval);
  const CaptureIntervalChoice intervalDefaults = captureIntervalChoice("", false, "", false);
  valid = valid && intervalDefaults.valid && intervalDefaults.ms == 0
      && std::string(intervalDefaults.source) == "default";
  const CaptureIntervalChoice intervalCli = captureIntervalChoice("16", true, "0", true);
  valid = valid && intervalCli.valid && intervalCli.ms == 16
      && std::string(intervalCli.source) == "cli";
  const CaptureIntervalChoice intervalEnv = captureIntervalChoice("", false, "33", true);
  valid = valid && intervalEnv.valid && intervalEnv.ms == 33
      && std::string(intervalEnv.source) == "env";
  const CaptureIntervalChoice intervalBadEnv = captureIntervalChoice("", false, "bogus", true);
  valid = valid && !intervalBadEnv.valid && intervalBadEnv.ms == 0;

  // Real environment reads for the two new diagnostic flags, restored after.
  wchar_t savedBuffers[16]{};
  const DWORD savedBuffersLength = GetEnvironmentVariableW(L"ARC_POWER_PRESENT_BUFFERS", savedBuffers,
      static_cast<DWORD>(std::size(savedBuffers)));
  SetEnvironmentVariableW(L"ARC_POWER_PRESENT_BUFFERS", L"3");
  const std::string buffersEnvText = environmentText(L"ARC_POWER_PRESENT_BUFFERS");
  const PresentBuffersChoice buffersEnvChoice = presentBuffersChoice("", false, buffersEnvText, !buffersEnvText.empty());
  valid = valid && buffersEnvText == "3" && buffersEnvChoice.buffers == 3
      && std::string(buffersEnvChoice.source) == "env"
      && presentBuffersChoice("2", true, buffersEnvText, true).buffers == 2;
  if (savedBuffersLength && savedBuffersLength < std::size(savedBuffers))
    SetEnvironmentVariableW(L"ARC_POWER_PRESENT_BUFFERS", savedBuffers);
  else SetEnvironmentVariableW(L"ARC_POWER_PRESENT_BUFFERS", nullptr);

  wchar_t savedInterval[16]{};
  const DWORD savedIntervalLength = GetEnvironmentVariableW(L"ARC_POWER_CAPTURE_INTERVAL_MS", savedInterval,
      static_cast<DWORD>(std::size(savedInterval)));
  SetEnvironmentVariableW(L"ARC_POWER_CAPTURE_INTERVAL_MS", L"33");
  const std::string intervalEnvText = environmentText(L"ARC_POWER_CAPTURE_INTERVAL_MS");
  const CaptureIntervalChoice intervalEnvChoice = captureIntervalChoice("", false, intervalEnvText, !intervalEnvText.empty());
  valid = valid && intervalEnvText == "33" && intervalEnvChoice.ms == 33
      && std::string(intervalEnvChoice.source) == "env"
      && captureIntervalChoice("0", true, intervalEnvText, true).ms == 0;
  if (savedIntervalLength && savedIntervalLength < std::size(savedInterval))
    SetEnvironmentVariableW(L"ARC_POWER_CAPTURE_INTERVAL_MS", savedInterval);
  else SetEnvironmentVariableW(L"ARC_POWER_CAPTURE_INTERVAL_MS", nullptr);

  if (!valid) { error("presenter-selection probe failed"); return false; }
  std::cout << "presenter-selection-probe capture-wgc=" << reportedWgc << std::endl;
  std::cout << "presenter-selection-probe capture-dda=" << reportedDda << std::endl;
  std::cout << "presenter-selection-probe scale-dda-warning=" << scaleRefusal << std::endl;
  std::cout << "presenter-selection-probe PASS auto=legacy-default env-flip=rejected cli-flip=diagnostic-only"
      << " cli-over-env reporting=exact capture=cli-over-env unknown=warn+auto"
      << " fallback=legacy-set-reported scale-dda-refused"
      << " tuning=defaults(latency=2,newestOnly=0,cadence=source,buffers=2,captureIntervalMs=0)"
      << " cli-over-env cadence=cli-over-env buffers=cli-over-env captureInterval=cli-over-env warnings=exact"
      << " tick=minTicks(default2,cli1,env1,invalid->2) clock-fallback=reported"
      << std::endl;
  return true;
}

// CPU-only probe: pins the GPU-priority flag parser, strict ranges, hard
// realtime exclusion, CLI > env precedence, the absolute-priority bit encoding
// and the exact INFO GPU_PRIORITY report line. No device or process priority
// is changed.
bool nativeGpuPriorityProbe() {
  const auto parses = [](const char* text, const char* canonical) {
    GpuPrioritySpec spec;
    GpuPriorityParseError parseError = GpuPriorityParseError::HardRealtime;
    if (!parseGpuPrioritySpec(text, spec, parseError) || parseError != GpuPriorityParseError::None) {
      error(std::string("gpu-priority parser rejected: ") + text);
      return false;
    }
    const std::string actual = gpuPriorityCanonical(spec);
    if (actual != canonical) {
      error(std::string("gpu-priority canonical mismatch for ") + text + ": " + actual);
      return false;
    }
    return true;
  };
  const auto rejects = [](const char* text, GpuPriorityParseError expected) {
    GpuPrioritySpec spec;
    GpuPriorityParseError parseError = GpuPriorityParseError::None;
    if (parseGpuPrioritySpec(text, spec, parseError) || parseError != expected || !spec.off()) {
      error(std::string("gpu-priority parser accepted or misclassified: ") + text);
      return false;
    }
    return true;
  };

  GpuPrioritySpec spec;
  GpuPriorityParseError parseError = GpuPriorityParseError::None;
  bool valid = parseGpuPrioritySpec("", spec, parseError) && parseError == GpuPriorityParseError::None
      && spec.off() && gpuPriorityCanonical(spec) == "off"
      && parses("off", "off")
      && parses("rel:-7", "rel:-7") && parses("rel:0", "rel:0") && parses("rel:7", "rel:7")
      && parses("abs:16", "abs:16") && parses("abs:29", "abs:29")
      && parses("proc:high", "proc:high") && parses("proc:realtime", "proc:realtime")
      && parses("proc:high,abs:16", "abs:16,proc:high")
      && parses("rel:7,proc:high", "rel:7,proc:high")
      && parses("abs:16,proc:realtime", "abs:16,proc:realtime");

  valid = valid && rejects("rel:-8", GpuPriorityParseError::Invalid)
      && rejects("rel:8", GpuPriorityParseError::Invalid)
      && rejects("rel:", GpuPriorityParseError::Invalid)
      && rejects("rel:+1", GpuPriorityParseError::Invalid)
      && rejects("rel:-0", GpuPriorityParseError::Invalid)
      && rejects("rel:07", GpuPriorityParseError::Invalid)
      && rejects("rel: 1", GpuPriorityParseError::Invalid)
      && rejects("rel:1 ", GpuPriorityParseError::Invalid)
      && rejects("REL:1", GpuPriorityParseError::Invalid)
      && rejects("abs:0", GpuPriorityParseError::Invalid)
      && rejects("abs:1", GpuPriorityParseError::Invalid)
      && rejects("abs:15", GpuPriorityParseError::Invalid)
      && rejects("abs:-1", GpuPriorityParseError::Invalid)
      && rejects("abs:", GpuPriorityParseError::Invalid)
      && rejects("abs:+16", GpuPriorityParseError::Invalid)
      && rejects("abs:016", GpuPriorityParseError::Invalid)
      && rejects("abs:16 ", GpuPriorityParseError::Invalid)
      && rejects("abs:30", GpuPriorityParseError::HardRealtime)
      && rejects("abs:31", GpuPriorityParseError::HardRealtime)
      && rejects("abs:32", GpuPriorityParseError::HardRealtime)
      && rejects("abs:1000", GpuPriorityParseError::HardRealtime)
      && rejects("proc:normal", GpuPriorityParseError::Invalid)
      && rejects("proc:", GpuPriorityParseError::Invalid)
      && rejects("proc:HIGH", GpuPriorityParseError::Invalid)
      && rejects("proc:high ", GpuPriorityParseError::Invalid)
      && rejects("rel:7,abs:16", GpuPriorityParseError::Invalid)
      && rejects("abs:16,rel:7", GpuPriorityParseError::Invalid)
      && rejects("rel:7,rel:7", GpuPriorityParseError::Invalid)
      && rejects("proc:high,proc:high", GpuPriorityParseError::Invalid)
      && rejects("off,rel:1", GpuPriorityParseError::Invalid)
      && rejects("rel:1,off", GpuPriorityParseError::Invalid)
      && rejects("rel:1,", GpuPriorityParseError::Invalid)
      && rejects(",rel:1", GpuPriorityParseError::Invalid)
      && rejects("rel:7,bogus", GpuPriorityParseError::Invalid)
      && rejects("proc:high,abs:30", GpuPriorityParseError::HardRealtime)
      && rejects("abs:30,proc:high", GpuPriorityParseError::HardRealtime);

  // Absolute-mode encoding: bit 30 (D3DKMT_SETCONTEXTSCHEDULINGPRIORITY_ABSOLUTE)
  // ORed with the 5-bit priority value, soft-realtime band 16..29.
  valid = valid && kGpuPriorityAbsoluteFlag == 0x40000000
      && encodeAbsoluteGpuThreadPriority(16) == 0x40000010
      && encodeAbsoluteGpuThreadPriority(24) == 0x40000018
      && encodeAbsoluteGpuThreadPriority(29) == 0x4000001D
      && (encodeAbsoluteGpuThreadPriority(16) & 0x1F) == 16;

  // CLI > env > default precedence; an invalid or hard-realtime value falls
  // back to off and is never fatal.
  const GpuPriorityChoice defaults = gpuPriorityChoice("", false, "", false);
  valid = valid && defaults.valid && defaults.spec.off()
      && std::string(defaults.source) == "default";
  const GpuPriorityChoice cliWins = gpuPriorityChoice("rel:7", true, "abs:16", true);
  valid = valid && cliWins.valid && cliWins.spec.relative && cliWins.spec.relativePriority == 7
      && std::string(cliWins.source) == "cli";
  const GpuPriorityChoice envOnly = gpuPriorityChoice("", false, "abs:16", true);
  valid = valid && envOnly.valid && envOnly.spec.absolute && envOnly.spec.absolutePriority == 16
      && std::string(envOnly.source) == "env";
  const GpuPriorityChoice emptyCli = gpuPriorityChoice("", true, "rel:7", true);
  valid = valid && emptyCli.valid && emptyCli.spec.off() && std::string(emptyCli.source) == "cli";
  const GpuPriorityChoice badCli = gpuPriorityChoice("bogus", true, "rel:7", true);
  valid = valid && !badCli.valid && badCli.spec.off()
      && badCli.error == GpuPriorityParseError::Invalid && std::string(badCli.source) == "cli";
  const GpuPriorityChoice hardEnv = gpuPriorityChoice("", false, "abs:30", true);
  valid = valid && !hardEnv.valid && hardEnv.spec.off()
      && hardEnv.error == GpuPriorityParseError::HardRealtime && std::string(hardEnv.source) == "env";

  valid = valid && std::string(gpuPriorityWarningText(true, GpuPriorityParseError::Invalid))
          == "--gpu-priority expects off|rel:-7..7|abs:16..29|proc:high|proc:realtime; using off"
      && std::string(gpuPriorityWarningText(false, GpuPriorityParseError::Invalid))
          == "ARC_POWER_GPU_PRIORITY expects off|rel:-7..7|abs:16..29|proc:high|proc:realtime; using off"
      && std::string(gpuPriorityWarningText(true, GpuPriorityParseError::HardRealtime))
          == "--gpu-priority abs:30+ rejected (30 = hard realtime, 31 = internal use); using off"
      && std::string(gpuPriorityWarningText(false, GpuPriorityParseError::HardRealtime))
          == "ARC_POWER_GPU_PRIORITY abs:30+ rejected (30 = hard realtime, 31 = internal use); using off";

  // Actual argv matching path used by wmain: the exact empty CLI form
  // --gpu-priority= is present and resolves to off/source=cli, overriding a
  // non-empty environment value; value forms work; a missing '=' is ignored.
  {
    wchar_t arg0[] = L"ArcPower.ScreenSharpen";
    wchar_t argEmpty[] = L"--gpu-priority=";
    wchar_t argCapture[] = L"--capture=wgc";
    wchar_t* argvEmpty[] = {arg0, argEmpty, argCapture};
    std::string argvValue;
    bool argvPresent = false;
    parseGpuPriorityArguments(3, argvEmpty, argvValue, argvPresent);
    valid = valid && argvPresent && argvValue.empty();
    const GpuPriorityChoice emptyCliArgv = gpuPriorityChoice(
        argvValue, argvPresent, "abs:16", true);
    valid = valid && emptyCliArgv.valid && emptyCliArgv.spec.off()
        && std::string(emptyCliArgv.source) == "cli";

    wchar_t argValue[] = L"--gpu-priority=rel:7";
    wchar_t* argvValueArray[] = {arg0, argValue};
    parseGpuPriorityArguments(2, argvValueArray, argvValue, argvPresent);
    valid = valid && argvPresent && argvValue == "rel:7";
    const GpuPriorityChoice explicitCliArgv = gpuPriorityChoice(
        argvValue, argvPresent, "abs:16", true);
    valid = valid && explicitCliArgv.valid && explicitCliArgv.spec.relative
        && explicitCliArgv.spec.relativePriority == 7
        && std::string(explicitCliArgv.source) == "cli";

    wchar_t argNoEquals[] = L"--gpu-priority";
    wchar_t argWrong[] = L"--gpu-priorityx=abs:16";
    wchar_t* argvNoFlag[] = {arg0, argNoEquals, argWrong};
    parseGpuPriorityArguments(3, argvNoFlag, argvValue, argvPresent);
    valid = valid && !argvPresent && argvValue.empty();
    const GpuPriorityChoice noCliFallsToEnv = gpuPriorityChoice(
        argvValue, argvPresent, "abs:16", true);
    valid = valid && noCliFallsToEnv.valid && noCliFallsToEnv.spec.absolute
        && noCliFallsToEnv.spec.absolutePriority == 16
        && std::string(noCliFallsToEnv.source) == "env";
  }

  // Real environment read, restored after the probe; CLI still wins.
  wchar_t saved[128]{};
  const DWORD savedLength = GetEnvironmentVariableW(L"ARC_POWER_GPU_PRIORITY", saved,
      static_cast<DWORD>(std::size(saved)));
  SetEnvironmentVariableW(L"ARC_POWER_GPU_PRIORITY", L"proc:high,abs:16");
  const std::string envText = gpuPriorityEnvironmentValue();
  const GpuPriorityChoice envChoice = gpuPriorityChoice("", false, envText, !envText.empty());
  valid = valid && envText == "proc:high,abs:16" && envChoice.valid
      && gpuPriorityCanonical(envChoice.spec) == "abs:16,proc:high"
      && std::string(envChoice.source) == "env"
      && gpuPriorityChoice("off", true, envText, true).spec.off();
  // Empty CLI from the actual argv path overrides this real environment value.
  {
    wchar_t arg0[] = L"ArcPower.ScreenSharpen";
    wchar_t argEmpty[] = L"--gpu-priority=";
    wchar_t* argvEmpty[] = {arg0, argEmpty};
    std::string argvValue;
    bool argvPresent = false;
    parseGpuPriorityArguments(2, argvEmpty, argvValue, argvPresent);
    const GpuPriorityChoice argvEmptyOverEnv = gpuPriorityChoice(
        argvValue, argvPresent, envText, !envText.empty());
    valid = valid && argvPresent && argvValue.empty() && envText == "proc:high,abs:16"
        && argvEmptyOverEnv.valid && argvEmptyOverEnv.spec.off()
        && std::string(argvEmptyOverEnv.source) == "cli";
  }
  SetEnvironmentVariableW(L"ARC_POWER_GPU_PRIORITY", L"abs:30");
  const std::string hardEnvText = gpuPriorityEnvironmentValue();
  const GpuPriorityChoice hardEnvChoice = gpuPriorityChoice("", false, hardEnvText, !hardEnvText.empty());
  valid = valid && hardEnvText == "abs:30" && !hardEnvChoice.valid
      && hardEnvChoice.error == GpuPriorityParseError::HardRealtime && hardEnvChoice.spec.off();
  if (savedLength && savedLength < std::size(saved)) SetEnvironmentVariableW(L"ARC_POWER_GPU_PRIORITY", saved);
  else SetEnvironmentVariableW(L"ARC_POWER_GPU_PRIORITY", nullptr);

  // Process priority readback names and exact report format.
  valid = valid && gpuPriorityProcessClassName(IDLE_PRIORITY_CLASS) == "idle"
      && gpuPriorityProcessClassName(BELOW_NORMAL_PRIORITY_CLASS) == "below-normal"
      && gpuPriorityProcessClassName(NORMAL_PRIORITY_CLASS) == "normal"
      && gpuPriorityProcessClassName(ABOVE_NORMAL_PRIORITY_CLASS) == "above-normal"
      && gpuPriorityProcessClassName(HIGH_PRIORITY_CLASS) == "high"
      && gpuPriorityProcessClassName(REALTIME_PRIORITY_CLASS) == "realtime"
      && gpuPriorityProcessClassName(0) == "unavailable"
      && gpuPriorityProcessClassName(0x1234) == "unknown";
  // Scope parser, precedence, invalid fallback and actual argv/env paths.
  {
    GpuPriorityScope parsedScope = GpuPriorityScope::Render;
    valid = valid && parseGpuPriorityScope("all", parsedScope) && parsedScope == GpuPriorityScope::All
        && parseGpuPriorityScope("render", parsedScope) && parsedScope == GpuPriorityScope::Render
        && !parseGpuPriorityScope("", parsedScope) && parsedScope == GpuPriorityScope::Render
        && !parseGpuPriorityScope("Render", parsedScope)
        && !parseGpuPriorityScope("render ", parsedScope)
        && !parseGpuPriorityScope("on", parsedScope)
        && !parseGpuPriorityScope("ALL", parsedScope);
    const GpuPriorityScopeChoice scopeDefaults = gpuPriorityScopeChoice("", false, "", false);
    valid = valid && scopeDefaults.valid && scopeDefaults.scope == GpuPriorityScope::All
        && std::string(scopeDefaults.source) == "default";
    const GpuPriorityScopeChoice scopeCliWins = gpuPriorityScopeChoice("render", true, "all", true);
    valid = valid && scopeCliWins.valid && scopeCliWins.scope == GpuPriorityScope::Render
        && std::string(scopeCliWins.source) == "cli";
    const GpuPriorityScopeChoice scopeEnvOnly = gpuPriorityScopeChoice("", false, "render", true);
    valid = valid && scopeEnvOnly.valid && scopeEnvOnly.scope == GpuPriorityScope::Render
        && std::string(scopeEnvOnly.source) == "env";
    const GpuPriorityScopeChoice scopeBadCli = gpuPriorityScopeChoice("bogus", true, "render", true);
    valid = valid && !scopeBadCli.valid && scopeBadCli.scope == GpuPriorityScope::All
        && std::string(scopeBadCli.source) == "cli";
    const GpuPriorityScopeChoice scopeBadEnv = gpuPriorityScopeChoice("", false, "bogus", true);
    valid = valid && !scopeBadEnv.valid && scopeBadEnv.scope == GpuPriorityScope::All
        && std::string(scopeBadEnv.source) == "env";
    const GpuPriorityScopeChoice scopeEmptyCli = gpuPriorityScopeChoice("", true, "render", true);
    valid = valid && !scopeEmptyCli.valid && scopeEmptyCli.scope == GpuPriorityScope::All
        && std::string(scopeEmptyCli.source) == "cli";
    valid = valid && std::string(gpuPriorityScopeWarningText(true))
            == "--gpu-priority-scope expects all|render; using all"
        && std::string(gpuPriorityScopeWarningText(false))
            == "ARC_POWER_GPU_PRIORITY_SCOPE expects all|render; using all";

    {
      wchar_t arg0[] = L"ArcPower.ScreenSharpen";
      wchar_t argScope[] = L"--gpu-priority-scope=render";
      wchar_t argGpu[] = L"--gpu-priority=abs:24";
      wchar_t* argvScope[] = {arg0, argScope, argGpu};
      std::string argvValue;
      bool argvPresent = false;
      parseGpuPriorityScopeArguments(3, argvScope, argvValue, argvPresent);
      valid = valid && argvPresent && argvValue == "render";
      const GpuPriorityScopeChoice scopeArgv = gpuPriorityScopeChoice(
          argvValue, argvPresent, "all", true);
      valid = valid && scopeArgv.valid && scopeArgv.scope == GpuPriorityScope::Render
          && std::string(scopeArgv.source) == "cli";

      wchar_t argScopeOnly[] = L"--gpu-priority=abs:24";
      wchar_t* argvNoScope[] = {arg0, argScopeOnly};
      parseGpuPriorityScopeArguments(2, argvNoScope, argvValue, argvPresent);
      valid = valid && !argvPresent && argvValue.empty();
      const GpuPriorityScopeChoice scopeFallsToEnv = gpuPriorityScopeChoice(
          argvValue, argvPresent, "render", true);
      valid = valid && scopeFallsToEnv.valid && scopeFallsToEnv.scope == GpuPriorityScope::Render
          && std::string(scopeFallsToEnv.source) == "env";

      wchar_t argScopeEmpty[] = L"--gpu-priority-scope=";
      wchar_t* argvScopeEmpty[] = {arg0, argScopeEmpty};
      parseGpuPriorityScopeArguments(2, argvScopeEmpty, argvValue, argvPresent);
      valid = valid && argvPresent && argvValue.empty();
      const GpuPriorityScopeChoice emptyOverEnv = gpuPriorityScopeChoice(
          argvValue, argvPresent, "render", true);
      valid = valid && !emptyOverEnv.valid && emptyOverEnv.scope == GpuPriorityScope::All
          && std::string(emptyOverEnv.source) == "cli";
    }

    wchar_t savedScope[64]{};
    const DWORD savedScopeLength = GetEnvironmentVariableW(L"ARC_POWER_GPU_PRIORITY_SCOPE",
        savedScope, static_cast<DWORD>(std::size(savedScope)));
    SetEnvironmentVariableW(L"ARC_POWER_GPU_PRIORITY_SCOPE", L"render");
    const std::string scopeEnvText = gpuPriorityScopeEnvironmentValue();
    const GpuPriorityScopeChoice realEnvChoice = gpuPriorityScopeChoice(
        "", false, scopeEnvText, !scopeEnvText.empty());
    valid = valid && scopeEnvText == "render" && realEnvChoice.valid
        && realEnvChoice.scope == GpuPriorityScope::Render
        && std::string(realEnvChoice.source) == "env"
        && gpuPriorityScopeChoice("all", true, scopeEnvText, true).scope == GpuPriorityScope::All;
    SetEnvironmentVariableW(L"ARC_POWER_GPU_PRIORITY_SCOPE", L"bogus");
    const std::string badScopeEnvText = gpuPriorityScopeEnvironmentValue();
    const GpuPriorityScopeChoice badRealEnv = gpuPriorityScopeChoice(
        "", false, badScopeEnvText, !badScopeEnvText.empty());
    valid = valid && badScopeEnvText == "bogus" && !badRealEnv.valid
        && badRealEnv.scope == GpuPriorityScope::All
        && std::string(badRealEnv.source) == "env";
    if (savedScopeLength && savedScopeLength < std::size(savedScope))
      SetEnvironmentVariableW(L"ARC_POWER_GPU_PRIORITY_SCOPE", savedScope);
    else SetEnvironmentVariableW(L"ARC_POWER_GPU_PRIORITY_SCOPE", nullptr);
  }

  // Init plan: scope=all applies GPU at init; scope=render defers a rel/abs
  // GPU token to per-render boost/restore while process tokens stay init-once.
  {
    GpuPrioritySpec absSpec;
    GpuPriorityParseError absError = GpuPriorityParseError::None;
    valid = valid && parseGpuPrioritySpec("abs:24", absSpec, absError);
    const GpuPriorityInitPlan allPlan = gpuPriorityInitPlan(absSpec, GpuPriorityScope::All);
    valid = valid && allPlan.applyGpuAtInit && !allPlan.deferGpuToRender
        && !allPlan.renderRestoreRequired && !allPlan.applyProcessAtInit;
    const GpuPriorityInitPlan renderPlan = gpuPriorityInitPlan(absSpec, GpuPriorityScope::Render);
    valid = valid && !renderPlan.applyGpuAtInit && renderPlan.deferGpuToRender
        && renderPlan.renderRestoreRequired && !renderPlan.applyProcessAtInit;

    GpuPrioritySpec combinedSpec;
    GpuPriorityParseError combinedError = GpuPriorityParseError::None;
    valid = valid && parseGpuPrioritySpec("proc:high,abs:24", combinedSpec, combinedError);
    const GpuPriorityInitPlan combinedRender = gpuPriorityInitPlan(combinedSpec, GpuPriorityScope::Render);
    valid = valid && !combinedRender.applyGpuAtInit && combinedRender.deferGpuToRender
        && combinedRender.renderRestoreRequired && combinedRender.applyProcessAtInit;

    GpuPrioritySpec offSpec;
    const GpuPriorityInitPlan offRender = gpuPriorityInitPlan(offSpec, GpuPriorityScope::Render);
    valid = valid && !offRender.applyGpuAtInit && !offRender.deferGpuToRender
        && !offRender.renderRestoreRequired && !offRender.applyProcessAtInit;
  }

  // Fallback decision and ordering model: boost before render, wait after
  // EndQuery+Flush, restore before Present, timeout/failure still restores.
  {
    const GpuRenderPriorityAfterWait ready = gpuRenderPriorityAfterWait(true, GpuPriorityWaitOutcome::Ready);
    const GpuRenderPriorityAfterWait timeout = gpuRenderPriorityAfterWait(true, GpuPriorityWaitOutcome::Timeout);
    const GpuRenderPriorityAfterWait failed = gpuRenderPriorityAfterWait(true, GpuPriorityWaitOutcome::Failed);
    const GpuRenderPriorityAfterWait idle = gpuRenderPriorityAfterWait(false, GpuPriorityWaitOutcome::Timeout);
    valid = valid && ready.restoreRequired && ready.presentAllowed && !ready.countTimeout
        && timeout.restoreRequired && timeout.presentAllowed && timeout.countTimeout
        && failed.restoreRequired && failed.presentAllowed && failed.countTimeout
        && !idle.restoreRequired && idle.presentAllowed && !idle.countTimeout;
    using Step = GpuRenderPriorityStep;
    valid = valid && gpuRenderPriorityStepsValid(
            std::vector<Step>{Step::Boost, Step::Render, Step::EndQuery, Step::Flush,
                Step::WaitReady, Step::Restore, Step::Present})
        && gpuRenderPriorityStepsValid(
            std::vector<Step>{Step::Boost, Step::Render, Step::EndQuery, Step::Flush,
                Step::WaitTimeout, Step::Restore, Step::Present})
        && gpuRenderPriorityStepsValid(
            std::vector<Step>{Step::Boost, Step::Render, Step::EndQuery, Step::Flush,
                Step::WaitFailed, Step::Restore, Step::Present})
        && gpuRenderPriorityStepsValid(
            std::vector<Step>{Step::Boost, Step::Render, Step::Restore})
        && gpuRenderPriorityStepsValid(
            std::vector<Step>{Step::Render, Step::Present})
        && !gpuRenderPriorityStepsValid(
            std::vector<Step>{Step::Render, Step::Boost, Step::EndQuery, Step::Flush,
                Step::WaitReady, Step::Restore, Step::Present})
        && !gpuRenderPriorityStepsValid(
            std::vector<Step>{Step::Boost, Step::Render, Step::WaitReady, Step::EndQuery,
                Step::Flush, Step::Restore, Step::Present})
        && !gpuRenderPriorityStepsValid(
            std::vector<Step>{Step::Boost, Step::Render, Step::EndQuery, Step::Flush,
                Step::WaitReady, Step::Present, Step::Restore})
        && !gpuRenderPriorityStepsValid(
            std::vector<Step>{Step::Boost, Step::Render, Step::EndQuery, Step::Flush,
                Step::WaitTimeout, Step::Present})
        && !gpuRenderPriorityStepsValid(
            std::vector<Step>{Step::Render, Step::EndQuery, Step::Flush, Step::WaitReady,
                Step::Restore, Step::Present});
  }

  GpuPriorityReport offReport;
  offReport.gpuThreadPriorityAvailable = true;
  valid = valid && gpuPriorityReportLine(offReport)
          == "INFO GPU_PRIORITY requested=off applied=off hr=0x00000000 gpuThreadPriority=0"
             " processPriorityClass=normal source=default processHr=0x00000000 scope=all";
  GpuPriorityReport refused;
  refused.requested = "abs:24,proc:realtime";
  refused.applied = "none";
  refused.hr = E_INVALIDARG;
  refused.gpuThreadPriorityAvailable = false;
  refused.processPriorityClass = "high";
  refused.source = "env";
  refused.processHr = HRESULT_FROM_WIN32(ERROR_PRIVILEGE_NOT_HELD);
  refused.scope = "render";
  valid = valid && gpuPriorityReportLine(refused)
          == "INFO GPU_PRIORITY requested=abs:24,proc:realtime applied=none hr=0x80070057"
             " gpuThreadPriority=unavailable processPriorityClass=high source=env"
             " processHr=0x80070522 scope=render";

  if (!valid) { error("gpu-priority probe failed"); return false; }
  std::cout << "gpu-priority-probe PASS parse=off-rel-abs-proc-combo"
      << " invalid=warn+off hard-realtime=rejected precedence=cli-over-env"
      << " empty-cli-argv=off-over-env encoding=0x40000000|n report=exact processClass=exact"
      << " scope=all-render precedence=cli-over-env invalid=warn+all"
      << " renderPlan=deferred+proc-init-once order=boost-render-wait-restore-present"
      << " fallback=timeout-restores+present"
      << std::endl;
  return true;
}

HWND matchingForeground(DWORD pid) {
  HWND foreground = GetForegroundWindow();
  if (!foreground) return nullptr;
  HWND root = GetAncestor(foreground, GA_ROOT);
  if (!root) root = foreground;
  DWORD actualPid{}; GetWindowThreadProcessId(root, &actualPid);
  if (actualPid != pid || !IsWindowVisible(root) || IsIconic(root)) return nullptr;
  return root;
}

bool processCreationMatches(DWORD pid, unsigned long long expectedCreation) {
  if (!pid || !expectedCreation) return false;
  HANDLE process = OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION | SYNCHRONIZE, FALSE, pid);
  if (!process) return false;
  FILETIME created{}, exited{}, kernel{}, user{};
  const bool read = GetProcessTimes(process, &created, &exited, &kernel, &user) != FALSE;
  const bool alive = WaitForSingleObject(process, 0) == WAIT_TIMEOUT;
  CloseHandle(process);
  const unsigned long long actual = (static_cast<unsigned long long>(created.dwHighDateTime) << 32) | created.dwLowDateTime;
  return read && alive && actual == expectedCreation;
}

bool sameProcessSession(DWORD pid) {
  DWORD targetSession{}, currentSession{};
  return ProcessIdToSessionId(pid, &targetSession) && ProcessIdToSessionId(GetCurrentProcessId(), &currentSession)
      && targetSession == currentSession;
}

RECT visibleBounds(HWND target) {
  RECT bounds{};
  HRESULT hr = DwmGetWindowAttribute(target, DWMWA_EXTENDED_FRAME_BOUNDS, &bounds, sizeof(bounds));
  if (FAILED(hr)) {
    if (!GetWindowRect(target, &bounds)) throw hresult_error(HRESULT_FROM_WIN32(GetLastError()), L"GetWindowRect failed");
  }
  return bounds;
}

RECT clientScreenBounds(HWND target) {
  RECT client{};
  if (!GetClientRect(target, &client)) throw hresult_error(HRESULT_FROM_WIN32(GetLastError()), L"GetClientRect failed");
  POINT topLeft{client.left, client.top}, bottomRight{client.right, client.bottom};
  if (!ClientToScreen(target, &topLeft) || !ClientToScreen(target, &bottomRight))
    throw hresult_error(HRESULT_FROM_WIN32(GetLastError()), L"ClientToScreen failed");
  return RECT{topLeft.x, topLeft.y, bottomRight.x, bottomRight.y};
}

bool resolveWindowCaptureClientCrop(HWND target, UINT frameWidth, UINT frameHeight,
    const RECT& clientBounds, UINT& sourceX, UINT& sourceY) {
  const LONG clientWidth = clientBounds.right - clientBounds.left;
  const LONG clientHeight = clientBounds.bottom - clientBounds.top;
  if (!target || clientWidth <= 0 || clientHeight <= 0) return false;
  const auto exactSize = [&](LONG width, LONG height) {
    return width > 0 && height > 0 && frameWidth == static_cast<UINT>(width) && frameHeight == static_cast<UINT>(height);
  };
  if (exactSize(clientWidth, clientHeight)) { sourceX = sourceY = 0; return true; }

  RECT windowBounds{};
  if (GetWindowRect(target, &windowBounds) && exactSize(windowBounds.right - windowBounds.left, windowBounds.bottom - windowBounds.top)) {
    const LONG x = clientBounds.left - windowBounds.left;
    const LONG y = clientBounds.top - windowBounds.top;
    if (x >= 0 && y >= 0 && x + clientWidth <= static_cast<LONG>(frameWidth) && y + clientHeight <= static_cast<LONG>(frameHeight)) {
      sourceX = static_cast<UINT>(x); sourceY = static_cast<UINT>(y); return true;
    }
  }

  RECT visibleBounds{};
  if (SUCCEEDED(DwmGetWindowAttribute(target, DWMWA_EXTENDED_FRAME_BOUNDS, &visibleBounds, sizeof(visibleBounds)))
      && exactSize(visibleBounds.right - visibleBounds.left, visibleBounds.bottom - visibleBounds.top)) {
    const LONG x = clientBounds.left - visibleBounds.left;
    const LONG y = clientBounds.top - visibleBounds.top;
    if (x >= 0 && y >= 0 && x + clientWidth <= static_cast<LONG>(frameWidth) && y + clientHeight <= static_cast<LONG>(frameHeight)) {
      sourceX = static_cast<UINT>(x); sourceY = static_cast<UINT>(y); return true;
    }
  }
  return false;
}

void ensureOverlayClass() {
  WNDCLASSW wc{}; wc.lpfnWndProc = overlayProc; wc.hCursor = LoadCursorW(nullptr, MAKEINTRESOURCEW(32512)); wc.hInstance = GetModuleHandleW(nullptr); wc.lpszClassName = kOverlayClass;
  if (!RegisterClassW(&wc) && GetLastError() != ERROR_CLASS_ALREADY_EXISTS)
    throw hresult_error(HRESULT_FROM_WIN32(GetLastError()), L"RegisterClassW failed");
}

// --------------------------------------------------------------- presenter probe
// Diagnostic mode (--probe-presenter) that separates the helper's two halves:
// capture+GPU (cell A) and presentation (cells B/C). It reuses Runtime and
// WindowCapture unchanged, runs for a fixed number of seconds, and never
// touches the stdin command protocol.

enum class ProbePresenter { None, CaptureOnly, OverlayOnly, Both };
enum class ProbeParse { NotRequested, Requested, Invalid };

struct ProbeOptions {
  ProbePresenter presenter{ProbePresenter::None};
  unsigned seconds{140};
  bool geometryOutput{false};
  bool patternAnimated{false};
  bool affinity{true};
  DWORD targetPid{};
};

constexpr int kProbeSharpness = 50;

ProbeParse parseProbeArguments(int argc, wchar_t** argv, ProbeOptions& options) {
  bool requested = false;
  for (int index = 1; index < argc; ++index) {
    const std::wstring_view argument(argv[index]);
    std::wstring_view value;
    unsigned long long number{};
    if (probeValue(argument, L"--probe-presenter=", value)) {
      requested = true;
      if (value == L"capture-only") options.presenter = ProbePresenter::CaptureOnly;
      else if (value == L"overlay-only") options.presenter = ProbePresenter::OverlayOnly;
      else if (value == L"both") options.presenter = ProbePresenter::Both;
      else { error("--probe-presenter expects capture-only|overlay-only|both"); return ProbeParse::Invalid; }
    } else if (probeValue(argument, L"--probe-seconds=", value)) {
      if (!parseUnsignedDecimal(std::string(value.begin(), value.end()), 86400, number) || number == 0) {
        error("--probe-seconds expects 1..86400"); return ProbeParse::Invalid;
      }
      options.seconds = static_cast<unsigned>(number);
    } else if (probeValue(argument, L"--probe-geometry=", value)) {
      if (value == L"client") options.geometryOutput = false;
      else if (value == L"output") options.geometryOutput = true;
      else { error("--probe-geometry expects client|output"); return ProbeParse::Invalid; }
    } else if (probeValue(argument, L"--probe-pattern=", value)) {
      if (value == L"static") options.patternAnimated = false;
      else if (value == L"animated") options.patternAnimated = true;
      else { error("--probe-pattern expects static|animated"); return ProbeParse::Invalid; }
    } else if (probeValue(argument, L"--probe-affinity=", value)) {
      if (value == L"on") options.affinity = true;
      else if (value == L"off") options.affinity = false;
      else { error("--probe-affinity expects on|off"); return ProbeParse::Invalid; }
    } else if (probeValue(argument, L"--target-pid=", value)) {
      if (!parseUnsignedDecimal(std::string(value.begin(), value.end()), MAXDWORD, number) || number == 0) {
        error("--target-pid expects a nonzero decimal process id"); return ProbeParse::Invalid;
      }
      options.targetPid = static_cast<DWORD>(number);
    }
  }
  if (!requested) return ProbeParse::NotRequested;
  if (options.targetPid == 0) { error("--probe-presenter requires --target-pid=<decimal-pid>"); return ProbeParse::Invalid; }
  return ProbeParse::Requested;
}

// CPU-only probe: pins the capture timing aggregation, the recordCaptureTiming
// sample fields, and the --probe-presenter argument parser (valid forms and
// inert defaults). No device, capture session, window or input hook.
bool nativeCaptureTimingProbe() {
  // Empty input and exclusion of non-positive/NaN samples.
  const CaptureTimingSummary empty = summarizeCaptureTimingValues({}, true);
  bool valid = empty.count == 0 && empty.excluded == 0
      && empty.minMs == 0 && empty.medianMs == 0 && empty.p95Ms == 0 && empty.p99Ms == 0 && empty.maxMs == 0;

  const CaptureTimingSummary filtered =
      summarizeCaptureTimingValues({-1.0, 0.0, 4.0, 1.0, 3.0, 2.0}, true);
  valid = valid && filtered.count == 4 && filtered.excluded == 2
      && filtered.minMs == 1.0 && filtered.medianMs == 2.0 && filtered.p95Ms == 3.0
      && filtered.p99Ms == 3.0 && filtered.maxMs == 4.0;

  std::vector<double> ascending;
  for (int value = 1; value <= 101; ++value) ascending.push_back(static_cast<double>(value));
  const CaptureTimingSummary exact = summarizeCaptureTimingValues(ascending, true);
  valid = valid && exact.count == 101 && exact.excluded == 0 && exact.minMs == 1.0
      && exact.medianMs == 51.0 && exact.p95Ms == 96.0 && exact.p99Ms == 100.0 && exact.maxMs == 101.0;

  // Submission gap path keeps every sample (no non-positive filter).
  const CaptureTimingSummary unfiltered = summarizeCaptureTimingValues({0.0, 2.0, 1.0}, false);
  valid = valid && unfiltered.count == 3 && unfiltered.excluded == 0
      && unfiltered.minMs == 0.0 && unfiltered.medianMs == 1.0 && unfiltered.maxMs == 2.0;

  // Field extraction: sourceGap skips the first sample's zero gap, age skips
  // the unavailable timestamp (-1), and renderCpu reports all positive samples.
  const std::vector<CaptureTiming> samples{
      {0.0, 5.0, 4.0}, {10.0, 7.0, 2.0}, {20.0, -1.0, 1.0}};
  const CaptureTimingSummary gaps = summarizeCaptureTimingField(samples, &CaptureTiming::sourceGap);
  const CaptureTimingSummary ages = summarizeCaptureTimingField(samples, &CaptureTiming::age);
  const CaptureTimingSummary cpu = summarizeCaptureTimingField(samples, &CaptureTiming::renderCpu);
  valid = valid && gaps.count == 2 && gaps.excluded == 1 && gaps.minMs == 10.0
      && gaps.medianMs == 10.0 && gaps.maxMs == 20.0;
  valid = valid && ages.count == 2 && ages.excluded == 1 && ages.minMs == 5.0
      && ages.maxMs == 7.0;
  valid = valid && cpu.count == 3 && cpu.excluded == 0 && cpu.minMs == 1.0 && cpu.maxMs == 4.0;

  // recordCaptureTiming stays inert off the env-gated diagnostic path and
  // fills the source gap, capture age and render CPU fields when enabled.
  {
    Runtime runtime;
    runtime.recordCaptureTiming(100000, 1000, 2000);
    valid = valid && runtime.captureTimings.empty();
    runtime.captureStatsEnabled = true;
    LARGE_INTEGER frequency{};
    QueryPerformanceFrequency(&frequency);
    const double frequencyHz = static_cast<double>(frequency.QuadPart);
    const long long base = Runtime::qpc();
    const long long timestampBase = static_cast<long long>(
        static_cast<double>(base) * 10000000.0 / frequencyHz);
    const auto ticksForMs = [&](double ms) {
      return static_cast<long long>(std::llround(ms * frequencyHz / 1000.0));
    };
    runtime.recordCaptureTiming(timestampBase + 20000, base + ticksForMs(7.0), base + ticksForMs(11.0));
    runtime.recordCaptureTiming(timestampBase + 40000, base + ticksForMs(11.0), base + ticksForMs(14.0));
    valid = valid && runtime.captureTimings.size() == 2;
    if (valid) {
      const auto& first = runtime.captureTimings[0];
      const auto& second = runtime.captureTimings[1];
      const auto approximately = [](double a, double b) { return std::fabs(a - b) < 0.05; };
      valid = valid && first.sourceGap == 0.0 && approximately(first.age, 5.0)
          && approximately(first.renderCpu, 4.0);
      valid = valid && approximately(second.sourceGap, 2.0) && approximately(second.age, 7.0)
          && approximately(second.renderCpu, 3.0);
    }
  }

  // --probe-presenter parsing: both/overlay-only/capture-only forms, defaults,
  // and that unrelated product flags are not consumed or defaulted here.
  {
    wchar_t arg0[] = L"ArcPower.ScreenSharpen";
    wchar_t arg1[] = L"--probe-presenter=both";
    wchar_t arg2[] = L"--target-pid=1234";
    wchar_t arg3[] = L"--probe-seconds=30";
    wchar_t* argv[] = {arg0, arg1, arg2, arg3};
    ProbeOptions options{};
    const ProbeParse parse = parseProbeArguments(4, argv, options);
    valid = valid && parse == ProbeParse::Requested
        && options.presenter == ProbePresenter::Both && options.targetPid == 1234
        && options.seconds == 30 && !options.geometryOutput && !options.patternAnimated && options.affinity;
  }
  {
    wchar_t arg0[] = L"ArcPower.ScreenSharpen";
    wchar_t arg1[] = L"--probe-presenter=overlay-only";
    wchar_t arg2[] = L"--target-pid=42";
    wchar_t arg3[] = L"--capture=wgc";
    wchar_t* argv[] = {arg0, arg1, arg2, arg3};
    ProbeOptions options{};
    const ProbeParse parse = parseProbeArguments(4, argv, options);
    valid = valid && parse == ProbeParse::Requested
        && options.presenter == ProbePresenter::OverlayOnly && options.targetPid == 42
        && options.seconds == 140 && options.affinity;
  }
  {
    wchar_t arg0[] = L"ArcPower.ScreenSharpen";
    wchar_t arg1[] = L"--probe-presenter=capture-only";
    wchar_t arg2[] = L"--target-pid=1";
    wchar_t arg3[] = L"--probe-seconds=86400";
    wchar_t arg4[] = L"--probe-geometry=output";
    wchar_t arg5[] = L"--probe-pattern=animated";
    wchar_t arg6[] = L"--probe-affinity=off";
    wchar_t* argv[] = {arg0, arg1, arg2, arg3, arg4, arg5, arg6};
    ProbeOptions options{};
    const ProbeParse parse = parseProbeArguments(7, argv, options);
    valid = valid && parse == ProbeParse::Requested
        && options.presenter == ProbePresenter::CaptureOnly && options.targetPid == 1
        && options.seconds == 86400 && options.geometryOutput && options.patternAnimated
        && !options.affinity;
  }
  {
    wchar_t arg0[] = L"ArcPower.ScreenSharpen";
    wchar_t arg1[] = L"--target-pid=1234";
    wchar_t* argv[] = {arg0, arg1};
    ProbeOptions options{};
    valid = valid && parseProbeArguments(2, argv, options) == ProbeParse::NotRequested;
  }

  if (!valid) { error("capture-timing probe failed"); return false; }
  std::cout << "capture-timing-probe PASS metrics=min-median-p95-p99-max-count"
      << " sourceGap-excluded=1 age-excluded=1 record=enabled-only"
      << " presenterParse=both,overlay-only,capture-only,defaults" << std::endl;
  return true;
}

BOOL WINAPI probeControlHandler(DWORD type) {
  if (type == CTRL_C_EVENT || type == CTRL_BREAK_EVENT || type == CTRL_CLOSE_EVENT) {
    requestStop();
    return TRUE;
  }
  return FALSE;
}

struct ProbeTargetSearch { DWORD pid{}; HWND best{}; long long area{}; };

BOOL CALLBACK probeTargetWindowCallback(HWND window, LPARAM context) {
  auto& search = *reinterpret_cast<ProbeTargetSearch*>(context);
  DWORD pid{};
  GetWindowThreadProcessId(window, &pid);
  if (pid != search.pid) return TRUE;
  if (!IsWindowVisible(window) || IsIconic(window)) return TRUE;
  if (GetWindow(window, GW_OWNER)) return TRUE;
  if (GetWindowLongPtrW(window, GWL_EXSTYLE) & WS_EX_TOOLWINDOW) return TRUE;
  RECT bounds{};
  if (!GetWindowRect(window, &bounds)) return TRUE;
  const long long area = static_cast<long long>(bounds.right - bounds.left) * static_cast<long long>(bounds.bottom - bounds.top);
  if (area > search.area) { search.area = area; search.best = window; }
  return TRUE;
}

HWND probeTargetWindow(DWORD pid) {
  if (!pid) return nullptr;
  const HWND foreground = matchingForeground(pid);
  if (foreground) return foreground;
  ProbeTargetSearch search; search.pid = pid;
  EnumWindows(probeTargetWindowCallback, reinterpret_cast<LPARAM>(&search));
  return search.best;
}

// Synthetic overlay content for the overlay-only cell: no capture, but a real
// GPU pass and a real present of the same layered composed surface.
class SyntheticOverlaySource {
 public:
  bool create(ID3D11Device* device, ID3D11DeviceContext* context, UINT width, UINT height) {
    if (!device || !context || !width || !height) return false;
    context_ = context; width_ = width; height_ = height;
    D3D11_TEXTURE2D_DESC desc{};
    desc.Width = width; desc.Height = height; desc.MipLevels = 1; desc.ArraySize = 1;
    desc.Format = DXGI_FORMAT_B8G8R8A8_UNORM; desc.SampleDesc.Count = 1;
    desc.Usage = D3D11_USAGE_DYNAMIC; desc.BindFlags = D3D11_BIND_SHADER_RESOURCE;
    desc.CPUAccessFlags = D3D11_CPU_ACCESS_WRITE;
    if (FAILED(device->CreateTexture2D(&desc, nullptr, &texture_))) return false;
    if (FAILED(device->CreateShaderResourceView(texture_.Get(), nullptr, &srv_))) return false;
    return fill(0);
  }
  ID3D11Texture2D* texture() const { return texture_.Get(); }
  ID3D11ShaderResourceView* srv() const { return srv_.Get(); }
  bool fill(unsigned phase) {
    if (!context_ || !texture_) return false;
    D3D11_MAPPED_SUBRESOURCE mapped{};
    if (FAILED(context_->Map(texture_.Get(), 0, D3D11_MAP_WRITE_DISCARD, 0, &mapped))) return false;
    auto* rows = static_cast<unsigned char*>(mapped.pData);
    for (UINT y = 0; y < height_; ++y) {
      auto* pixel = reinterpret_cast<unsigned*>(rows + static_cast<size_t>(y) * mapped.RowPitch);
      for (UINT x = 0; x < width_; ++x) {
        const unsigned band = ((x + phase) % 96u) < 48u ? 0x60u : 0x00u;
        const unsigned red = (x * 255u) / width_;
        const unsigned green = (y * 255u) / height_;
        pixel[x] = 0xFF000000u | (red << 16) | (green << 8) | band;  // BGRA
      }
    }
    context_->Unmap(texture_.Get(), 0);
    return true;
  }
 private:
  ComPtr<ID3D11Texture2D> texture_;
  ComPtr<ID3D11ShaderResourceView> srv_;
  ID3D11DeviceContext* context_{};
  UINT width_{}, height_{};
};

bool runPresenterProbe(const ProbeOptions& options) {
  const bool overlayOnly = options.presenter == ProbePresenter::OverlayOnly;
  const bool captureOnly = options.presenter == ProbePresenter::CaptureOnly;
  const bool captureMode = !overlayOnly;  // capture-only and both capture frames
  const char* modeName = captureOnly ? "capture-only" : overlayOnly ? "overlay-only" : "both";
  const char* cellName = captureOnly ? "A" : overlayOnly ? (options.affinity ? "B" : "C") : "both";
  const char* geometryName = options.geometryOutput ? "output" : "client";
  const char* patternName = options.patternAnimated ? "animated" : "static";
  const char* affinityName = options.affinity ? "on" : "off";

  // A mode may only run when it can honour the requested capture route. Do not
  // relabel an incompatible request: reject it and mark the cell invalid.
  const char* invalidReason = probeCaptureRejection(overlayOnly, captureMode, g_capturePreference);
  if (invalidReason) {
    error(std::string("PROBE cell=") + cellName + " invalid=1 reason=" + invalidReason
        + " capturePreference=" + capturePreferenceName(g_capturePreference)
        + " mode=" + modeName + "; this cell cannot honour the capture request");
    statusLine(std::string("INFO PROBE cell=") + cellName + " complete=0 invalid=1 reason=" + invalidReason
        + " capturePreference=" + capturePreferenceName(g_capturePreference) + " mode=" + modeName);
    return false;
  }

  const CaptureRoute captureRoute = captureMode ? CaptureRoute::Wgc : CaptureRoute::None;
  ensureOverlayClass();
  SetConsoleCtrlHandler(probeControlHandler, TRUE);
  statusLine(std::string("INFO PROBE presenterPreference=") + (g_presenterPreference == PresenterPreference::Auto ? "auto"
      : g_presenterPreference == PresenterPreference::Flip ? "flip" : "legacy")
      + " capturePreference=" + capturePreferenceName(g_capturePreference)
      + " capture=" + captureRouteName(captureRoute));
  statusLine(std::string("INFO PROBE cell=") + cellName + " seconds=" + std::to_string(options.seconds)
      + " affinity=" + affinityName + " geometry=" + geometryName + " mode=" + modeName
      + " pattern=" + patternName + " capture=" + captureRouteName(captureRoute)
      + " targetPid=" + std::to_string(options.targetPid) + " start=1");

  Runtime runtime;
  runtime.captureDecision = CaptureDecision{captureRoute,
      captureMode ? CapturePreference::Wgc : CapturePreference::Auto, kCaptureReasonRequested, false};
  runtime.probeActive = true;
  runtime.probeAffinityEnabled = options.affinity;
  runtime.probeNoPresent = captureOnly;
  runtime.probeSuppressShow = captureOnly;

  const HANDLE createdEvent = CreateEventW(nullptr, TRUE, FALSE, nullptr);
  if (!createdEvent) throw hresult_error(HRESULT_FROM_WIN32(GetLastError()), L"Create probe frame event failed");
  struct ProbeEvent { HANDLE handle; ~ProbeEvent() { if (handle) CloseHandle(handle); } } frameEvent{createdEvent};
  WindowCapture windowCapture;

  const HWND target = probeTargetWindow(options.targetPid);
  if (!target)
    throw hresult_error(E_INVALIDARG, L"--target-pid has no visible top-level window in this session; start the game window first");
  const RECT clientBounds = clientScreenBounds(target);
  if (clientBounds.right <= clientBounds.left || clientBounds.bottom <= clientBounds.top)
    throw hresult_error(E_INVALIDARG, L"--target-pid window has an empty client area");

  runtime.initializeDevice(target, false);
  const RECT overlayBounds = options.geometryOutput ? runtime.outputBounds : clientBounds;
  runtime.createOverlay(overlayBounds, target, false, true);
  runtime.asrMode = false;
  runtime.viewport = RECT{0, 0, static_cast<LONG>(runtime.width), static_cast<LONG>(runtime.height)};

  SyntheticOverlaySource synthetic;
  if (overlayOnly) {
    constexpr UINT kSyntheticWidth = 320, kSyntheticHeight = 180;
    if (!synthetic.create(runtime.device.Get(), runtime.context.Get(), kSyntheticWidth, kSyntheticHeight))
      throw hresult_error(E_FAIL, L"Create synthetic overlay source failed");
    runtime.cropTexture = synthetic.texture();
    runtime.cropSrv = synthetic.srv();
    runtime.sourceWidth = kSyntheticWidth; runtime.sourceHeight = kSyntheticHeight;
    runtime.cropFormat = DXGI_FORMAT_B8G8R8A8_UNORM;
  } else if (!windowCapture.start(target, runtime.device.Get(), createdEvent, statusLine,
      static_cast<long long>(g_captureIntervalMs) * 10000LL)) {
    throw hresult_error(E_FAIL, L"Windows.Graphics.Capture could not start for --target-pid");
  }

  DWORD appliedAffinity{};
  const bool affinityReadable = GetWindowDisplayAffinity(runtime.overlay, &appliedAffinity) != FALSE;
  statusLine(std::string("INFO PROBE_WINDOW cell=") + cellName
      + " visible=" + (IsWindowVisible(runtime.overlay) ? "1" : "0")
      + " affinityApplied=" + affinityName
      + " affinityReadback=" + (affinityReadable ? std::to_string(static_cast<unsigned long>(appliedAffinity)) : std::string("unreadable"))
      + " width=" + std::to_string(runtime.width) + " height=" + std::to_string(runtime.height)
      + " presenterPath=" + (runtime.flipPresenter() ? "flip-discard-hwnd" : "legacy-composition"));

  const auto started = std::chrono::steady_clock::now();
  const auto deadline = started + std::chrono::seconds(options.seconds);
  unsigned long long renders = 0;
  unsigned long long capturedFrames = 0;
  unsigned phase = 0;
  bool geometryRejected = false;
  while (!g_stop.load() && std::chrono::steady_clock::now() < deadline) {
    pumpMessages();
    runtime.maybeEmitPeriodicSummary();
    try {
      if (overlayOnly) {
        if (runtime.tickCadence()) {
          // Tick cadence calibration: render a new synthetic frame ahead, wait
          // for a compositor tick, then present at most one completed frame
          // subject to --present-min-ticks. Never re-presents a sharpened frame.
          // Render-ahead and its non-blocking admission retry happen only
          // between tick waits (never in a blocking retry loop outside the
          // clock wait), so a wait for a frame-latency token cannot swallow a
          // tick edge and shift the min-ticks grid.
          const auto tickTryRenderSynthetic = [&]() {
            if (runtime.presentationPending || runtime.tickHasRenderedFrame || runtime.tickOccluded) return;
            if (!runtime.frameAdmitted && !runtime.admitCapturedFrame(0)) {
              ++runtime.admissionTimeouts;
              return;
            }
            if (options.patternAnimated) synthetic.fill(++phase);
            ++renders;
            if (!runtime.tickRenderSynthetic(runtime.sourceWidth, runtime.sourceHeight, kProbeSharpness)) {
              runtime.tickStaged = false;
              return;
            }
            runtime.tickStaged = false;
          };
          tickTryRenderSynthetic();
          CompositorTickWaitResult tickWait{CompositorTickWait::Timeout, 0};
          while (!g_stop.load() && std::chrono::steady_clock::now() < deadline) {
            pumpMessages();
            runtime.tickNoteWaitArm();
            tickWait = waitForCompositorTickSlice(2);
            runtime.tickNoteWaitResult(tickWait.outcome);
            pumpMessages();
            runtime.tickPollGpuReady();
            if (tickWait.outcome == CompositorTickWait::Tick
                || tickWait.outcome == CompositorTickWait::Stopped
                || tickWait.outcome == CompositorTickWait::Failed) break;
            if (tickWait.outcome == CompositorTickWait::Occluded) {
              runtime.tickOccluded = true;
              messageAwareDelay(8);
              pumpMessages();
              break;
            }
            // Timeout slice: retry the non-blocking render-ahead, then wait
            // again; the tick wait stays the central loop event.
            pumpMessages();
            tickTryRenderSynthetic();
          }
          if (tickWait.outcome == CompositorTickWait::Failed) {
            runtime.tickClockFailed = true;
            warning("PRESENT cadence=tick fallback=source reason=clock-wait-failed raw="
                + std::to_string(static_cast<unsigned long>(tickWait.raw)));
            statusLine("INFO PRESENT_TICK cadence=tick minTicks=" + std::to_string(g_presentMinTicks)
                + " clock=unavailable fallback=clock-wait-failed raw="
                + std::to_string(static_cast<unsigned long>(tickWait.raw)));
            continue;
          }
          if (tickWait.outcome == CompositorTickWait::Tick) {
            runtime.tickNoteEdge();
            runtime.tickOccluded = false;
            const TickPlanDecision plan = runtime.tickDecision();
            if (plan.action == TickPlanAction::Present) {
              const Runtime::TickPresentOutcome outcome = runtime.presentTickFrame();
              if (outcome == Runtime::TickPresentOutcome::Presented) {
                runtime.noteTickPresented();
                runtime.showOverlay();
                pumpMessages();
              } else if (outcome == Runtime::TickPresentOutcome::Occluded) {
                runtime.tickOccluded = true;
                runtime.tickHasRenderedFrame = false;
                runtime.tickRenderSubmitted = false;
                runtime.tickRenderComplete = false;
                messageAwareDelay(8);
              } else if (outcome == Runtime::TickPresentOutcome::Deferred) {
                // Keep the rendered frame pending; retry on a later tick.
              } else {
                runtime.tickHasRenderedFrame = false;
                runtime.tickRenderSubmitted = false;
                runtime.tickRenderComplete = false;
              }
            }
          }
          continue;
        }
        // Paced only by the composition waitable: no capture, no source arrival.
        if (!runtime.admitCapturedFrame(16)) { ++runtime.admissionTimeouts; pumpMessages(); continue; }
        if (options.patternAnimated) synthetic.fill(++phase);
        ++renders;
        const bool presented = runtime.render(runtime.cropTexture.Get(), runtime.sourceWidth,
            runtime.sourceHeight, kProbeSharpness);
        if (presented) { runtime.showOverlay(); pumpMessages(); }
        continue;
      }
      if (runtime.tickCadence()) {
        // Probe both cell under tick cadence: same drain-first, render-ahead,
        // GPU-submitted, no-duplicate policy as the product loop.
        const auto tickDrainLatest = [&]() {
          runtime.pollWgcReleases();
          ResetEvent(createdEvent);
          WindowCapture::Frame latest = windowCapture.nextNewestFrame(
              runtime.device.Get(), runtime.presentPacing.superseded);
          if (!latest.valid()) return;
          const RECT currentBounds = clientScreenBounds(target);
          const LONG cropWidth = currentBounds.right - currentBounds.left;
          const LONG cropHeight = currentBounds.bottom - currentBounds.top;
          UINT frameX = 0, frameY = 0;
          if (cropWidth <= 0 || cropHeight <= 0
              || !resolveWindowCaptureClientCrop(target, latest.width, latest.height, currentBounds, frameX, frameY)) {
            if (!geometryRejected) warning("probe frame geometry does not match the --target-pid client area; skipping misaligned frames");
            geometryRejected = true;
            ++runtime.droppedStaged;
            latest.close();
            return;
          }
          geometryRejected = false;
          ++capturedFrames;
          if (!runtime.stageCapturedFrame(std::move(latest), frameX, frameY,
                  static_cast<UINT>(cropWidth), static_cast<UINT>(cropHeight),
                  directSampleEligible(false, kProbeSharpness))) {
            ++runtime.droppedStaged;
            ++runtime.presentPacing.superseded;
            return;
          }
          if (runtime.tickStaged) ++runtime.presentPacing.superseded;
          runtime.tickStaged = true;
          runtime.tickStagedTimestamp100ns = runtime.stagedFrameTimestamp100ns;
        };
        const auto tickRenderAhead = [&]() {
          if (!tickMayRenderAhead(
                  tickReadyFrameHeld(runtime.presentationPending, runtime.frameAdmitted,
                      runtime.tickHasRenderedFrame),
                  runtime.tickStaged, runtime.tickOccluded))
            return;
          if (!runtime.frameAdmitted) {
            if (!runtime.admitCapturedFrame(0)) { ++runtime.admissionTimeouts; return; }
          }
          ++renders;
          const long long frameTimestamp = runtime.tickStagedTimestamp100ns;
          const auto beforeRender = runtime.captureStatsEnabled ? Runtime::qpc() : 0;
          const bool rendered = runtime.tickRenderPrepared(runtime.sourceWidth, runtime.sourceHeight,
              false, kProbeSharpness);
          if (runtime.captureStatsEnabled) runtime.recordCaptureTiming(frameTimestamp, beforeRender, Runtime::qpc());
          if (!rendered) {
            ++runtime.droppedStaged;
            ++runtime.presentPacing.superseded;
            runtime.tickStaged = false;
            return;
          }
          runtime.tickStaged = false;
        };
        CompositorTickWaitResult tickWait{CompositorTickWait::Timeout, 0};
        while (!g_stop.load() && std::chrono::steady_clock::now() < deadline) {
          pumpMessages();
          tickDrainLatest();
          tickRenderAhead();
          runtime.tickNoteWaitArm();
          tickWait = waitForCompositorTickSlice(2);
          runtime.tickNoteWaitResult(tickWait.outcome);
          pumpMessages();
          runtime.tickPollGpuReady();
          runtime.pollWgcReleases();
          if (tickWait.outcome == CompositorTickWait::Tick
              || tickWait.outcome == CompositorTickWait::Stopped
              || tickWait.outcome == CompositorTickWait::Failed) break;
          if (tickWait.outcome == CompositorTickWait::Occluded) {
            runtime.tickOccluded = true;
            messageAwareDelay(8);
            pumpMessages();
            runtime.pollWgcReleases();
            continue;
          }
        }
        if (tickWait.outcome == CompositorTickWait::Failed) {
          runtime.tickClockFailed = true;
          warning("PRESENT cadence=tick fallback=source reason=clock-wait-failed raw="
              + std::to_string(static_cast<unsigned long>(tickWait.raw)));
          statusLine("INFO PRESENT_TICK cadence=tick minTicks=" + std::to_string(g_presentMinTicks)
              + " clock=unavailable fallback=clock-wait-failed raw="
              + std::to_string(static_cast<unsigned long>(tickWait.raw)));
          runtime.tickStaged = false;
          runtime.tickHasRenderedFrame = false;
          runtime.tickRenderSubmitted = false;
          runtime.tickRenderComplete = false;
          continue;
        }
        if (tickWait.outcome == CompositorTickWait::Tick) {
          runtime.tickNoteEdge();
          runtime.tickOccluded = false;
          // Plan against the frame prepared ahead; the tick edge never drains
          // or renders over a ready frame (same policy as the product loop).
          const TickPlanDecision plan = runtime.tickDecision();
          if (plan.action == TickPlanAction::Present) {
            const Runtime::TickPresentOutcome outcome = runtime.presentTickFrame();
            if (outcome == Runtime::TickPresentOutcome::Presented) {
              runtime.noteTickPresented();
              runtime.showOverlay();
              pumpMessages();
            } else if (outcome == Runtime::TickPresentOutcome::Occluded) {
              runtime.tickOccluded = true;
              runtime.tickHasRenderedFrame = false;
              runtime.tickRenderSubmitted = false;
              runtime.tickRenderComplete = false;
              messageAwareDelay(8);
            } else if (outcome == Runtime::TickPresentOutcome::Deferred) {
              // Keep the rendered frame pending; retry on a later tick.
            } else {
              runtime.tickHasRenderedFrame = false;
              runtime.tickRenderSubmitted = false;
              runtime.tickRenderComplete = false;
            }
          }
        }
        continue;
      }
      if (!runtime.frameAdmitted && !runtime.admitCapturedFrame(16)) { ++runtime.admissionTimeouts; pumpMessages(); continue; }
      ResetEvent(createdEvent);
      // --newest-only=1 drains every queued capture and keeps only the newest;
      // each replaced frame is counted as superseded, never as abandoned. The
      // default keeps the historical bounded drain (newest of at most two).
      // Display cadence also never queues more than one pending render, so it
      // always drains to the newest capture and counts the replaced ones.
      const bool newestDrain = g_newestOnly || runtime.displayCadence();
      WindowCapture::Frame frame = newestDrain
          ? windowCapture.nextNewestFrame(runtime.device.Get(), runtime.presentPacing.superseded)
          : windowCapture.nextFrame(runtime.device.Get());
      const CadenceAction action = cadenceAction(
          runtime.displayCadence() ? PresentCadence::Display : PresentCadence::Source,
          frame.texture && frame.width && frame.height, runtime.hasRenderedContent);
      if (!frame.texture || !frame.width || !frame.height) {
        if (action == CadenceAction::PresentDuplicate && runtime.frameAdmitted) {
          // Display tick without a new capture: re-present the image already on
          // screen, never re-run the shader, never count a discard.
          if (runtime.presentOverlay()) {
            ++runtime.presentPacing.duplicatePresents;
            runtime.showOverlay();
          }
          pumpMessages();
          continue;
        }
        ++runtime.noCapture16Waits;
        MsgWaitForMultipleObjectsEx(1, &createdEvent, 16, QS_ALLINPUT, MWMO_INPUTAVAILABLE);
        pumpMessages();
        continue;
      }
      const RECT currentBounds = clientScreenBounds(target);
      const LONG cropWidth = currentBounds.right - currentBounds.left;
      const LONG cropHeight = currentBounds.bottom - currentBounds.top;
      UINT sourceX = 0, sourceY = 0;
      if (cropWidth <= 0 || cropHeight <= 0
          || !resolveWindowCaptureClientCrop(target, frame.width, frame.height, currentBounds, sourceX, sourceY)) {
        if (!geometryRejected) warning("probe frame geometry does not match the --target-pid client area; skipping misaligned frames");
        geometryRejected = true;
        ++runtime.droppedStaged;
        frame.close();
        messageAwareDelay(50);
        continue;
      }
      geometryRejected = false;
      ++capturedFrames;
      ++renders;
      const long long frameTimestamp = frame.timestamp100ns;
      const auto beforeRender = runtime.captureStatsEnabled ? Runtime::qpc() : 0;
      bool presented = false;
      if (directSampleEligible(false, kProbeSharpness)) {
        // Direct-sample probe route: stage the WGC frame (no crop copy) and let
        // renderPreparedFrame draw straight from it; the ring polls on the next
        // frame and at teardown.
        runtime.pollWgcReleases();
        if (!runtime.stageCapturedFrame(std::move(frame), sourceX, sourceY,
                static_cast<UINT>(cropWidth), static_cast<UINT>(cropHeight), true)) {
          ++runtime.droppedStaged;
          ++runtime.presentPacing.superseded;
          messageAwareDelay(20);
          continue;
        }
        presented = runtime.renderPreparedFrame(static_cast<UINT>(cropWidth),
            static_cast<UINT>(cropHeight), false, kProbeSharpness);
        runtime.pollWgcReleases();
      } else {
        presented = runtime.renderCapturedWindow(frame.texture.Get(), sourceX, sourceY,
            static_cast<UINT>(cropWidth), static_cast<UINT>(cropHeight), false, kProbeSharpness);
        frame.close();
      }
      if (runtime.captureStatsEnabled) runtime.recordCaptureTiming(frameTimestamp, beforeRender, Runtime::qpc());
      if (presented) runtime.showOverlay();
    } catch (const hresult_error& e) {
      warning("probe frame failed (HRESULT " + std::to_string(static_cast<unsigned long>(e.code().value)) + "): " + to_string(e.message()));
      messageAwareDelay(100);
    }
  }

  const double elapsedSeconds = std::chrono::duration<double>(std::chrono::steady_clock::now() - started).count();
  statusLine(std::string("INFO PROBE_WINDOW cell=") + cellName
      + " visible=" + (IsWindowVisible(runtime.overlay) ? "1" : "0")
      + " everShown=" + (runtime.overlayVisible ? "1" : "0")
      + " affinityApplied=" + affinityName + " at=exit");
  // Count a still-pending frame as a discard before reporting so teardown can
  // never hide one. destroyOverlay then sees the cleared state.
  runtime.discardPendingFrame();
  const bool cancelled = g_stop.load();
  // Completion requires mode-appropriate work: capture cells need captured
  // frames, overlay cells need presents. "both" needs both halves.
  const bool modeWork = captureOnly ? capturedFrames > 0
      : overlayOnly ? runtime.capturePresents > 0
      : capturedFrames > 0 && runtime.capturePresents > 0;
  const bool complete = !cancelled && modeWork;
  const unsigned long long presents = runtime.capturePresents;
  const unsigned long long abandoned = runtime.presentPacing.abandoned;
  const unsigned long long stillDrawing = runtime.presentPacing.stillDrawing;
  const unsigned long long failures = runtime.presentPacing.failures;
  const unsigned long long occluded = runtime.presentPacing.occluded;
  const unsigned softwareAdmissionDepthMax = runtime.presentPacing.admissionDepthMax;
  runtime.probePresentedFps = elapsedSeconds > 0 ? static_cast<double>(presents) / elapsedSeconds : 0.0;
  windowCapture.stop();
  statusLine(std::string("INFO PROBE cell=") + cellName + " complete=" + (complete ? "1" : "0")
      + " cancelled=" + (cancelled ? "1" : "0") + " modeWork=" + (modeWork ? "1" : "0")
      + " elapsedSeconds=" + formatFixed(elapsedSeconds, 2)
      + " capturedFrames=" + std::to_string(capturedFrames)
      + " renders=" + std::to_string(renders) + " presents=" + std::to_string(presents)
      + " abandoned=" + std::to_string(abandoned) + " presentStillDrawing=" + std::to_string(stillDrawing)
      + " presentFailures=" + std::to_string(failures) + " presentOccluded=" + std::to_string(occluded)
      + " superseded=" + std::to_string(runtime.presentPacing.superseded)
      + " duplicatePresents=" + std::to_string(runtime.presentPacing.duplicatePresents)
      + " presentedFps=" + formatFixed(runtime.probePresentedFps, 2)
      + " softwareAdmissionDepthMax=" + std::to_string(softwareAdmissionDepthMax)
      + " cadence=" + presentCadenceName(g_presentCadence)
      + runtime.tickReportSuffix());
  if (!complete)
    warning(std::string("PROBE cell=") + cellName + " incomplete: cancelled=" + (cancelled ? "1" : "0")
        + " modeWork=" + (modeWork ? "1" : "0") + "; complete=0");
  runtime.destroyOverlay();
  return complete;
}

void run(bool readCommandInput = true) {
  Runtime runtime;
  runtime.ddaCadenceEnabled = environmentFlagEnabled(L"ARC_POWER_DDA_CADENCE");
  // The capture override is resolved once per run, per product route. SCALE is
  // window capture only: decideCapture refuses dda for it. The legacy SET route
  // is desktop-scoped by contract and keeps Desktop Duplication.
  const CaptureDecision scaleCapture = decideCapture(g_capturePreference, CaptureContext::ScaleWindow);
  const CaptureDecision legacyCapture = decideCapture(g_capturePreference, CaptureContext::LegacySet);
  const char* const scaleCaptureRefusal = captureRefusalWarning(scaleCapture);
  bool scaleCaptureRefusalReported = false;
  bool legacyCaptureFallbackReported = false;
  ThumbnailAsrRuntime thumbnailAsr;
  WindowCapture windowCapture;
  HANDLE captureFrameEvent = CreateEventW(nullptr, TRUE, FALSE, nullptr);
  if (!captureFrameEvent) throw hresult_error(HRESULT_FROM_WIN32(GetLastError()), L"Create window-capture frame event failed");
  ensureOverlayClass();
  statusLine("READY screen-sharpen-v1");
  if (readCommandInput) {
    std::thread inputThread(readCommands);
    inputThread.detach();
  }
  Command command{};
  unsigned long long seenRevision = 0;
  HWND activeWindow = nullptr;
  bool activeAnnounced = false;
  bool asrGraphicsReset = false;
  bool asrFillCoverReported = false;
  bool captureGeometryRejected = false;
  auto nextForegroundCheck = std::chrono::steady_clock::time_point::min();
  bool forceIdentityRefresh = true;
  RECT lastBounds{};
  RECT validatedClientBounds{};
  bool hasValidatedClientBounds = false;

  auto hideOverlay = [&]() {
    hasValidatedClientBounds = false;
    forceIdentityRefresh = true;
    // Release the combined blank/snapshot and restore the native cursor before
    // the transform stops or the overlay is destroyed. No-op for the DWM and
    // AIS-only routes.
    g_combinedAsrCursor.release();
    g_cursorTransform.stop();
    runtime.destroyOverlay();
    if (activeAnnounced) { statusLine("IDLE"); activeAnnounced = false; }
  };
  auto resetActive = [&]() {
    windowCapture.stop();
    hideOverlay(); activeWindow = nullptr;
  };

  try {
    while (!g_stop.load()) {
      pumpMessages();
      // Combined overlay gesture reconcile once per main-loop tick, before any
      // early-return branch, whenever combined geometry is active.
      reconcileCombinedOverlayGestures(runtime.overlay);
      runtime.maybeEmitPeriodicSummary();
      Command incoming = currentCommand();
      if (incoming.revision != seenRevision) { command = incoming; seenRevision = incoming.revision; resetActive(); thumbnailAsr.reset(); asrGraphicsReset = false; captureGeometryRejected = false; ResetEvent(captureFrameEvent); }
      if ((!command.asr && command.percent <= 0) || command.pid == 0) { resetActive(); thumbnailAsr.reset(); runtime.resetGraphics(); lastBounds = {}; messageAwareDelay(40); continue; }

      // A SCALE command that asked for Desktop Duplication is refused by the
      // resolver above; say so once, visibly, before window capture runs.
      if (command.scale && scaleCaptureRefusal && !scaleCaptureRefusalReported) {
        scaleCaptureRefusalReported = true;
        warning(scaleCaptureRefusal);
      }

      // Capture route for SCALE: always window capture. decideCapture refuses
      // Desktop Duplication for SCALE, so this branch owns every SCALE command.
      if (command.scale && scaleCapture.route == CaptureRoute::Wgc) {
        // Per-tick combined cursor upkeep. Constructed before try so every
        // continue/exception path in this branch (not only present/capture)
        // re-asserts the sprite/blank or falls back visibly.
        auto combinedCursorTick = [&]() {
          if (!g_combinedAsrCursor.prepared()) return;
          if (!runtime.overlay || !runtime.overlayVisible) return;
          if (g_combinedAsrCursor.tick(runtime.overlay) == CombinedAsrCursor::TickResult::RoutingFailed) {
            hideOverlay();
            messageAwareDelay(500);
          }
        };
        ScopeExit<decltype(combinedCursorTick)> combinedCursorTickGuard{combinedCursorTick};
        try {
          runtime.captureDecision = scaleCapture;
          // R4: cheap foreground/window checks stay per iteration; expensive
          // process-identity and monitor checks run at most once per 100 ms and
          // are force-refreshed on command/identity/foreground/geometry/WGC/
          // overlay/error triggers. The time-based check also revalidates after
          // any accumulated wait/failure that reaches 100 ms.
          const auto identityNow = std::chrono::steady_clock::now();
          HWND foreground = matchingForeground(command.pid);
          if (!foreground) {
            windowCapture.stop();
            hideOverlay(); activeWindow = nullptr;
            messageAwareDelay(40); continue;
          }
          if (foreground != activeWindow) forceIdentityRefresh = true;
          if (forceIdentityRefresh || identityNow >= nextForegroundCheck) {
            forceIdentityRefresh = false;
            nextForegroundCheck = identityNow + std::chrono::milliseconds(kWindowIdentityCheckMs);
            if (!processCreationMatches(command.pid, command.expectedCreation) || !sameProcessSession(command.pid)) {
              resetActive(); runtime.resetGraphics(); lastBounds = {};
              warning("window scaling target identity ended or changed; waiting for a fresh target selection");
              messageAwareDelay(200); continue;
            }
            if (foreground != activeWindow || !runtime.usesMonitor(foreground)) {
              windowCapture.stop();
              hideOverlay(); runtime.resetGraphics(); lastBounds = {};
              captureGeometryRejected = false;
              activeWindow = foreground;
              runtime.initializeDevice(foreground, false);
              statusLine("INFO Windows.Graphics.Capture active for selected window; output composition is window-scoped");
            }
          }
          const RECT clientBounds = clientScreenBounds(activeWindow);
          const LONG outputWidth = runtime.outputBounds.right - runtime.outputBounds.left;
          const LONG outputHeight = runtime.outputBounds.bottom - runtime.outputBounds.top;
          const LONG sourceWidth = clientBounds.right - clientBounds.left;
          const LONG sourceHeight = clientBounds.bottom - clientBounds.top;
          RECT clipped{
            (std::max)(clientBounds.left, runtime.outputBounds.left), (std::max)(clientBounds.top, runtime.outputBounds.top),
            (std::min)(clientBounds.right, runtime.outputBounds.right), (std::min)(clientBounds.bottom, runtime.outputBounds.bottom)
          };
          if (sourceWidth <= 0 || sourceHeight <= 0 || clipped.right <= clipped.left || clipped.bottom <= clipped.top
              || !rectEqual(clipped, clientBounds)) {
            windowCapture.stop(); hideOverlay(); lastBounds = {};
            warning("selected window must be fully visible on one display");
            messageAwareDelay(150); continue;
          }
          if (command.asr && (sourceWidth >= outputWidth || sourceHeight >= outputHeight)) {
            windowCapture.stop(); hideOverlay(); lastBounds = {};
            warning("upscaling requires a window smaller than the output display");
            messageAwareDelay(150); continue;
          }
          const RECT overlayBounds = command.asr ? runtime.outputBounds : clientBounds;
          const bool geometryChanged = hasValidatedClientBounds && !rectEqual(clientBounds, validatedClientBounds);
          if (geometryChanged) forceIdentityRefresh = true;
          // Stop presenting old geometry immediately, but wait for a valid capture
          // frame before creating a replacement overlay.
          if (runtime.overlay && (!rectEqual(overlayBounds, lastBounds) || runtime.asrMode != command.asr
              || geometryChanged)) {
            hideOverlay(); lastBounds = {};
          }
          if (!windowCapture.active()) {
            if (!windowCapture.start(activeWindow, runtime.device.Get(), captureFrameEvent, statusLine,
                    static_cast<long long>(g_captureIntervalMs) * 10000LL))
              throw hresult_error(E_FAIL, L"Windows.Graphics.Capture could not start for the selected window");
            ResetEvent(captureFrameEvent);
            forceIdentityRefresh = true;
          }
          // Poll the early-release ring every iteration: stageCapturedFrame
          // flushes its copy query, so slots free without waiting for a Present.
          runtime.pollWgcReleases();

          const auto applyOverlayGeometry = [&]() {
            if (command.asr) {
              // The same fill function the thumbnail route uses. The GPU
              // presenter draws through a viewport and cannot crop a negative
              // origin, so cover keeps fit geometry here and says so once.
              if (g_asrFill == ThumbnailFill::Cover && !asrFillCoverReported) {
                asrFillCoverReported = true;
                warning("--asr-fill=cover is only exact on the DWM thumbnail route; window capture keeps fit geometry");
              }
              const ThumbnailPointerMap asrMap = ThumbnailPointerMap::fill(gpuAsrFill(), runtime.outputBounds, clientBounds);
              runtime.viewport = outputLocalRect(asrMap.image, runtime.outputBounds);
              // Combined ASR+AIS host input region: the union of the visible
              // image and the source client (asrHostRegion), in overlay-local
              // coordinates, so a warped pointer inside the game client never
              // falls outside the overlay when fit/off-center overlaps a bar.
              runtime.setOverlayHitRegion(outputLocalRect(asrMap.asrHostRegion(clientBounds), runtime.outputBounds));
              g_mouse.game = activeWindow; g_mouse.gamePid = command.pid; g_mouse.viewport = asrMap.image;
              g_mouse.visible = asrMap.visible; g_mouse.source = clientBounds;
              g_mouse.sourceWidth = static_cast<UINT>(sourceWidth); g_mouse.sourceHeight = static_cast<UINT>(sourceHeight);
              g_combinedAsrCursor.updateGeometry(asrMap, clientBounds);
              if (g_cursorTransform.active() && !g_cursorTransform.matches(runtime.overlay, activeWindow, command.pid, clientBounds, g_mouse.viewport, asrMap.visible)) {
                g_cursorTransform.stop();
              }
            } else {
              runtime.viewport = RECT{0, 0, static_cast<LONG>(runtime.width), static_cast<LONG>(runtime.height)};
              g_mouse.game = nullptr; g_mouse.gamePid = 0; g_mouse.viewport = {}; g_mouse.visible = {}; g_mouse.source = {};
              g_mouse.sourceWidth = g_mouse.sourceHeight = 0;
            }
            validatedClientBounds = clientBounds;
            hasValidatedClientBounds = true;
          };

          // Tick-cadence presenter (--present-cadence=tick, legacy WGC chain
          // only). Source and display never enter this branch. It drains and
          // stages the newest capture BEFORE waiting (the display-cadence
          // experiment lost ~25% of captures by admitting first), renders and
          // flushes ONE ready frame ahead of the tick, and presents at most one
          // GPU-submitted new frame per compositor tick subject to
          // --present-min-ticks (GPU-submitted ordering: DXGI completes the
          // flushed render before display; the event query is diagnostic only
          // and never blocks Present). While a ready frame (submitted, query
          // pending or complete) waits for its tick, newer captures only
          // replace the staged slot and the tick edge never re-renders before
          // planning, so a submitted frame is not overwritten and its tick is
          // not dropped. The same sharpened frame is never presented twice
          // (duplicatePresents=0).
          if (runtime.tickCadence()) {
            const auto tickDrainLatest = [&]() {
              // Release finished copy queries before asking for a new WGC
              // frame so the 2-slot ring never holds the pool across a stage.
              runtime.pollWgcReleases();
              ResetEvent(captureFrameEvent);
              WindowCapture::Frame latest = windowCapture.nextNewestFrame(
                  runtime.device.Get(), runtime.presentPacing.superseded);
              if (!latest.valid()) return;
              UINT frameX = 0, frameY = 0;
              if (!resolveWindowCaptureClientCrop(activeWindow, latest.width, latest.height, clientBounds, frameX, frameY)) {
                if (!captureGeometryRejected) warning("Windows.Graphics.Capture frame geometry does not match the selected window client area; refusing to scale a misaligned image");
                captureGeometryRejected = true;
                hideOverlay(); lastBounds = {};
                ++runtime.droppedStaged;
                latest.close();
                return;
              }
              captureGeometryRejected = false;
              if (!runtime.stageCapturedFrame(std::move(latest), frameX, frameY,
                      static_cast<UINT>(sourceWidth), static_cast<UINT>(sourceHeight),
                      directSampleEligible(command.asr, command.percent))) {
                ++runtime.droppedStaged;
                ++runtime.presentPacing.superseded;
                return;
              }
              if (runtime.tickStaged) ++runtime.presentPacing.superseded;
              runtime.tickStaged = true;
              runtime.tickStagedTimestamp100ns = runtime.stagedFrameTimestamp100ns;
            };
            const auto tickRenderAhead = [&]() {
              // Render-ahead owns the back buffer only when no rendered ready
              // frame (submitted and waiting for its tick) is held. While
              // waiting for an eligible tick, newer captures replace the staged
              // slot and never touch the ready frame or reset its query.
              if (!tickMayRenderAhead(
                      tickReadyFrameHeld(runtime.presentationPending, runtime.frameAdmitted,
                          runtime.tickHasRenderedFrame),
                      runtime.tickStaged, runtime.tickOccluded))
                return;
              if (!runtime.overlay || !rectEqual(overlayBounds, lastBounds) || runtime.asrMode != command.asr) {
                // A fresh overlay resets per-overlay tick state; keep the
                // already-staged capture that triggered this creation.
                const long long stagedTimestamp = runtime.tickStagedTimestamp100ns;
                hideOverlay();
                // Capture the combined arm snapshot BEFORE overlay creation/show,
                // while GetCursorInfo still sees the game/desktop cursor.
                if (command.asr) {
                  const ThumbnailPointerMap combinedMap =
                      ThumbnailPointerMap::fill(gpuAsrFill(), runtime.outputBounds, clientBounds);
                  g_combinedAsrCursor.prepare(activeWindow, command.pid, clientBounds, combinedMap);
                }
                runtime.createOverlay(overlayBounds, activeWindow, command.asr, true);
                runtime.asrMode = command.asr;
                lastBounds = overlayBounds;
                forceIdentityRefresh = true;
                runtime.tickStaged = true;
                runtime.tickStagedTimestamp100ns = stagedTimestamp;
                runtime.stagedFrameTimestamp100ns = stagedTimestamp;
              }
              // Drain-first admission: only now take the presentation token,
              // after the newest capture is copied out of the WGC pool. The
              // staged capture stays queued if no token is available.
              if (!runtime.frameAdmitted) {
                if (!runtime.admitCapturedFrame(0)) {
                  ++runtime.admissionTimeouts;
                  return;
                }
              }
              applyOverlayGeometry();
              const long long frameTimestamp = runtime.tickStagedTimestamp100ns;
              const auto beforeRender = runtime.captureStatsEnabled ? Runtime::qpc() : 0;
              const bool rendered = runtime.tickRenderPrepared(static_cast<UINT>(sourceWidth),
                  static_cast<UINT>(sourceHeight), command.asr, command.percent);
              if (runtime.captureStatsEnabled) runtime.recordCaptureTiming(frameTimestamp, beforeRender, Runtime::qpc());
              if (!rendered) {
                ++runtime.droppedStaged;
                ++runtime.presentPacing.superseded;
                runtime.tickStaged = false;
                return;
              }
              runtime.tickStaged = false;
            };
            CompositorTickWaitResult tickWait{CompositorTickWait::Timeout, 0};
            const auto tickWaitDeadline = std::chrono::steady_clock::now() + std::chrono::milliseconds(60);
            for (;;) {
              pumpMessages();
              if (g_stop.load()) { tickWait.outcome = CompositorTickWait::Stopped; break; }
              tickDrainLatest();
              tickRenderAhead();
              if (std::chrono::steady_clock::now() >= tickWaitDeadline) break;
              runtime.tickNoteWaitArm();
              tickWait = waitForCompositorTickSlice(2);
              runtime.tickNoteWaitResult(tickWait.outcome);
              pumpMessages();
              runtime.tickPollGpuReady();
              runtime.pollWgcReleases();
              if (tickWait.outcome == CompositorTickWait::Tick
                  || tickWait.outcome == CompositorTickWait::Stopped
                  || tickWait.outcome == CompositorTickWait::Failed) break;
              if (tickWait.outcome == CompositorTickWait::Occluded) {
                runtime.tickOccluded = true;
                // Display off / occluded: never busy-spin on the clock API and
                // never start a new render while occluded.
                messageAwareDelay(8);
                pumpMessages();
                runtime.pollWgcReleases();
                continue;
              }
              // Timeout slice: keep draining captures into the staged slot and
              // rendering toward the tick while no ready frame is held.
            }
            if (tickWait.outcome == CompositorTickWait::Failed) {
              runtime.tickClockFailed = true;
              warning("PRESENT cadence=tick fallback=source reason=clock-wait-failed raw="
                  + std::to_string(static_cast<unsigned long>(tickWait.raw)));
              statusLine("INFO PRESENT_TICK cadence=tick minTicks=" + std::to_string(g_presentMinTicks)
                  + " clock=unavailable fallback=clock-wait-failed raw="
                  + std::to_string(static_cast<unsigned long>(tickWait.raw)));
              runtime.tickStaged = false;
              runtime.tickHasRenderedFrame = false;
              runtime.tickRenderSubmitted = false;
              runtime.tickRenderComplete = false;
              continue;
            }
            if (tickWait.outcome == CompositorTickWait::Tick) {
              runtime.tickNoteEdge();
              runtime.tickOccluded = false;
              // Plan against the frame prepared ahead. Never drain or render at
              // the tick edge: that is what overwrote a completed ready frame
              // and made its completion query incomplete before planning.
              const TickPlanDecision plan = runtime.tickDecision();
              if (plan.action == TickPlanAction::Present) {
                const Runtime::TickPresentOutcome outcome = runtime.presentTickFrame();
                if (outcome == Runtime::TickPresentOutcome::Presented) {
                  runtime.noteTickPresented();
                  runtime.showOverlay();
                  if (!activeAnnounced && runtime.overlayVisible) {
                    statusLine("ACTIVE " + std::to_string(command.pid) + " SCALE");
                    activeAnnounced = true;
                  }
                } else if (outcome == Runtime::TickPresentOutcome::Occluded) {
                  runtime.tickOccluded = true;
                  runtime.tickHasRenderedFrame = false;
                  runtime.tickRenderSubmitted = false;
                  runtime.tickRenderComplete = false;
                  messageAwareDelay(8);
                } else if (outcome == Runtime::TickPresentOutcome::Deferred) {
                  // WAS_STILL_DRAWING: keep the same rendered frame pending; a
                  // later eligible tick may retry it. Never a duplicate.
                } else {
                  runtime.tickHasRenderedFrame = false;
                  runtime.tickRenderSubmitted = false;
                  runtime.tickRenderComplete = false;
                }
              }
            }
            continue;
          }

          // Admission ordering: while not pending, take the presentation token
          // BEFORE checking out/staging a WGC frame. A timed-out admission
          // therefore has no captured frame to drop. While pending the token is
          // already held (and preserved across replacements), and WGC keeps
          // draining for latest-wins replacement. A held token is always carried
          // into rendering in the same iteration.
          const WgcAdmitPhase admit = wgcAdmitPhase(
              runtime.presentationPending, runtime.overlay != nullptr, runtime.frameAdmitted);
          if (admit == WgcAdmitPhase::BeforeDrain) {
            if (!runtime.admitCapturedFrame(16)) {
              ++runtime.admissionTimeouts;
              // Never wait 16 ms on the capture event alone here: the next
              // iteration's admitCapturedFrame waits on the frame-latency
              // waitable plus input, so a freed token is not missed.
              continue;
            }
          }
          // Re-poll after any admission wait: flushed copy queries complete
          // independently of Present, so ring slots must not stay held across
          // the wait and throttle the 2-frame WGC pool.
          runtime.pollWgcReleases();
          ResetEvent(captureFrameEvent);
          // Latest-wins: drain WGC even while Present is pending. While pending,
          // display cadence, or --newest-only, drain to the newest queued frame
          // and count every replaced older capture in superseded.
          WindowCapture::Frame frame;
          const bool newestDrain = runtime.presentationPending || g_newestOnly || runtime.displayCadence();
          frame = newestDrain
              ? windowCapture.nextNewestFrame(runtime.device.Get(), runtime.presentPacing.superseded)
              : windowCapture.nextFrame(runtime.device.Get());
          const bool haveCapture = frame.valid();
          const CadenceAction action = cadenceAction(
              runtime.displayCadence() ? PresentCadence::Display : PresentCadence::Source,
              haveCapture, runtime.hasRenderedContent);
          // Capture-event wait that polls the release ring before waiting and
          // slices any long wait to <=2 ms while a ring slot is inUse, so the
          // 2-slot ring can never sit on the entire WGC pool during a 16 ms
          // no-capture wait. Flushed copy queries release without a Present.
          const auto waitForCaptureOrRing = [&](DWORD timeoutMs) {
            runtime.pollWgcReleases();
            const bool ringHeld = runtime.hasPendingWgcRelease();
            if (ringHeld && timeoutMs > 2) timeoutMs = 2;
            else if (!ringHeld && timeoutMs >= 16) ++runtime.noCapture16Waits;
            MsgWaitForMultipleObjectsEx(1, &captureFrameEvent, timeoutMs, QS_ALLINPUT, MWMO_INPUTAVAILABLE);
            pumpMessages();
            runtime.pollWgcReleases();
          };
          bool presented = false;
          bool handledCapture = false;
          if (haveCapture) {
            UINT sourceX = 0, sourceY = 0;
            if (!resolveWindowCaptureClientCrop(activeWindow, frame.width, frame.height, clientBounds, sourceX, sourceY)) {
              if (!captureGeometryRejected) warning("Windows.Graphics.Capture frame geometry does not match the selected window client area; refusing to scale a misaligned image");
              captureGeometryRejected = true;
              hideOverlay(); lastBounds = {};
              ++runtime.droppedStaged;
              frame.close();
              messageAwareDelay(100);
              continue;
            }
            captureGeometryRejected = false;
            if (runtime.presentationPending) {
              // Pending image is already rendered in the back buffer and its
              // admission/waitable token is held. Only a strictly newer capture
              // replaces it; older captures are closed uncounted-as-rendered.
              if (frame.timestamp100ns > runtime.pendingTimestamp100ns) {
                if (!runtime.stageCapturedFrame(std::move(frame), sourceX, sourceY,
                        static_cast<UINT>(sourceWidth), static_cast<UINT>(sourceHeight),
                        directSampleEligible(command.asr, command.percent))) {
                  ++runtime.droppedStaged;
                  ++runtime.presentPacing.superseded;
                  waitForCaptureOrRing(1);
                  continue;
                }
                const long long frameTimestamp = runtime.stagedFrameTimestamp100ns;
                const long long previousPendingTimestamp = runtime.pendingTimestamp100ns;
                const long long previousPendingSince = runtime.pendingSinceQpc;
                runtime.replacePendingFrame();
                runtime.pendingTimestamp100ns = frameTimestamp;
                runtime.pendingSinceQpc = Runtime::qpc();
                applyOverlayGeometry();
                const auto beforeRender = runtime.captureStatsEnabled ? Runtime::qpc() : 0;
                presented = runtime.renderPreparedFrame(static_cast<UINT>(sourceWidth),
                    static_cast<UINT>(sourceHeight), command.asr, command.percent);
                if (runtime.captureStatsEnabled) runtime.recordCaptureTiming(frameTimestamp, beforeRender, Runtime::qpc());
                if (!presented && runtime.presentationPending && runtime.pendingReplacement) {
                  // renderPreparedFrame returned before beginRenderedFrame
                  // consumed the marker: keep the old pending image metadata.
                  runtime.pendingReplacement = false;
                  runtime.pendingTimestamp100ns = previousPendingTimestamp;
                  runtime.pendingSinceQpc = previousPendingSince;
                  ++runtime.droppedStaged;
                }
                handledCapture = true;
              } else {
                // Older than the pending image: never rendered or presented.
                frame.close();
                ++runtime.droppedStaged;
                ++runtime.presentPacing.superseded;
              }
            } else {
              if (!runtime.overlay || !rectEqual(overlayBounds, lastBounds) || runtime.asrMode != command.asr) {
                hideOverlay();
                // Capture the combined arm snapshot BEFORE overlay creation/show,
                // while GetCursorInfo still sees the game/desktop cursor rather
                // than a host-installed one.
                if (command.asr) {
                  const ThumbnailPointerMap combinedMap =
                      ThumbnailPointerMap::fill(gpuAsrFill(), runtime.outputBounds, clientBounds);
                  g_combinedAsrCursor.prepare(activeWindow, command.pid, clientBounds, combinedMap);
                }
                runtime.createOverlay(overlayBounds, activeWindow, command.asr, true);
                runtime.asrMode = command.asr;
                lastBounds = overlayBounds;
                forceIdentityRefresh = true;
              }
              // First-frame or recreated-overlay admission happens before the
              // frame is staged. On timeout the checked-out frame is released
              // and counted, never silently dropped.
              if (admit == WgcAdmitPhase::AfterOverlayCreate || !runtime.frameAdmitted) {
                if (!runtime.admitCapturedFrame(16)) {
                  ++runtime.admissionTimeouts;
                  ++runtime.droppedStaged;
                  ++runtime.presentPacing.superseded;
                  frame.close();
                  // Next iteration admits before draining (waitable + input);
                  // do not burn a 16 ms capture-event-only wait here.
                  continue;
                }
              }
              // Copy the WGC frame into cropTexture, save its timestamp, and hand
              // the WGC frame to the early-release query ring. The WGC surface is
              // never held through shader work or Present.
              if (!runtime.stageCapturedFrame(std::move(frame), sourceX, sourceY,
                      static_cast<UINT>(sourceWidth), static_cast<UINT>(sourceHeight),
                      directSampleEligible(command.asr, command.percent))) {
                ++runtime.droppedStaged;
                ++runtime.presentPacing.superseded;
                waitForCaptureOrRing(1);
                continue;
              }
              const long long frameTimestamp = runtime.stagedFrameTimestamp100ns;
              applyOverlayGeometry();
              const auto beforeRender = runtime.captureStatsEnabled ? Runtime::qpc() : 0;
              presented = runtime.renderPreparedFrame(static_cast<UINT>(sourceWidth),
                  static_cast<UINT>(sourceHeight), command.asr, command.percent);
              if (runtime.captureStatsEnabled) runtime.recordCaptureTiming(frameTimestamp, beforeRender, Runtime::qpc());
              if (!presented && runtime.presentationPending) {
                runtime.pendingTimestamp100ns = frameTimestamp;
                runtime.pendingSinceQpc = Runtime::qpc();
              }
              handledCapture = true;
            }
          }
          if (!handledCapture) {
            if (runtime.presentationPending) {
              const long long decisionNow = Runtime::qpc();
              const double pendingAgeMs = Runtime::qpcMs(decisionNow - runtime.pendingSinceQpc);
              const double sinceAttemptMs = runtime.lastPresentAttemptQpc
                  ? Runtime::qpcMs(decisionNow - runtime.lastPresentAttemptQpc) : kPendingRetryMs;
              const PendingDecision decision = pendingDecision(PendingInputs{
                  true, false, false, pendingAgeMs, sinceAttemptMs});
              if (decision == PendingDecision::DiscardStale) {
                runtime.discardStalePendingFrame();
              } else if (decision == PendingDecision::RetryPresent) {
                ++runtime.captureRetries;
                presented = runtime.presentOverlay();
              } else {
                // Sub-frame retry cadence (2 ms) on BOTH the waitable and the
                // capture event (+ input). Never wait until the 100 ms stale
                // bound to retry, and retry immediately when the waitable
                // signals a composition opportunity.
                const double toRetry = kPendingRetryMs - sinceAttemptMs;
                const double toStale = kPendingStaleMs - pendingAgeMs;
                const double waitMs = std::clamp((std::min)(toRetry, toStale), 1.0, 2.0);
                const DWORD timeoutMs = static_cast<DWORD>(std::ceil(waitMs));
                HANDLE pendingHandles[2]{captureFrameEvent, runtime.frameLatencyHandle};
                const DWORD pendingHandleCount = runtime.frameLatencyHandle ? 2u : 1u;
                const DWORD waitResult = MsgWaitForMultipleObjectsEx(pendingHandleCount, pendingHandles,
                    timeoutMs, QS_ALLINPUT, MWMO_INPUTAVAILABLE);
                pumpMessages();
                runtime.pollWgcReleases();
                if (runtime.frameLatencyHandle && waitResult == WAIT_OBJECT_0 + 1
                    && runtime.presentationPending) {
                  if (Runtime::qpcMs(Runtime::qpc() - runtime.pendingSinceQpc) >= kPendingStaleMs) {
                    runtime.discardStalePendingFrame();
                  } else {
                    ++runtime.captureRetries;
                    presented = runtime.presentOverlay();
                  }
                }
              }
            } else if (action == CadenceAction::PresentDuplicate && runtime.hasRenderedContent) {
              // Display cadence only: admit in the no-capture branch and
              // re-present the already-sharpened back buffer.
              if (!runtime.frameAdmitted && !runtime.admitCapturedFrame(16)) {
                ++runtime.admissionTimeouts;
                continue;
              }
              if (runtime.frameAdmitted) {
                presented = runtime.presentOverlay();
                if (presented) ++runtime.presentPacing.duplicatePresents;
                else if (runtime.presentationPending) {
                  // A rejected duplicate Present keeps the accepted back
                  // buffer pending; any newer positive-timestamp capture
                  // replaces it, otherwise retry/stale bounds apply.
                  runtime.pendingTimestamp100ns = 0;
                  runtime.pendingSinceQpc = Runtime::qpc();
                }
              }
            } else {
              // No capture. A token held from admission stays held while
              // waiting for the next capture event; poll the release ring in
              // <=2 ms slices while any slot is inUse so the WGC pool cannot
              // be starved before a full 16 ms wait.
              waitForCaptureOrRing(16);
            }
          }
          if (presented) {
            // The combined route arms and draws in the per-tick guard below
            // (after show, RestoreMode::Asr, snapshot/arrow first, routing
            // independent of sprite shape). AIS-only keeps show unchanged.
            runtime.showOverlay();
            if (!activeAnnounced && runtime.overlayVisible) {
              statusLine("ACTIVE " + std::to_string(command.pid) + " SCALE"); activeAnnounced = true;
            }
          }
        } catch (const hresult_error& e) {
          warning("window capture/scaling failed (HRESULT " + std::to_string(static_cast<unsigned long>(e.code().value)) + "): " + to_string(e.message()));
          windowCapture.stop(); hideOverlay(); runtime.resetGraphics(); activeWindow = nullptr; lastBounds = {};
          forceIdentityRefresh = true;
          messageAwareDelay(500);
        }
        continue;
      }

      // The DWM thumbnail route must remain ahead of every D3D/DDA setup call.
      // It does not share the legacy overlay's window procedure or mouse state.
      // SCALE is excluded because it always uses window capture, never DDA or
      // the DWM thumbnail route.
      if (command.asr && !command.scale) {
        if (!asrGraphicsReset) { runtime.resetGraphics(); lastBounds = {}; asrGraphicsReset = true; }
        thumbnailAsr.setFillMode(g_asrFill);
        bool thumbnailActive = thumbnailAsr.tick(command.pid, command.revision, command.expectedCreation);
        // The game polls its own absolute cursor, so the pointer must sit where
        // this route's messages say it does. That is routing, not drawing: the
        // warp is armed for as long as the block is active, whether or not the
        // game's WM_SETCURSOR answer asks for a pointer. Only the sprite follows
        // that answer, so a FALSE game keeps mapped, warped, forwarded input.
        auto keepWarped = [&]() -> bool {
          if (!thumbnailActive) return false;
          const auto& map = thumbnailAsr.map();
          const bool sprite = thumbnailAsr.sprite();
          const HCURSOR shape = sprite ? thumbnailAsr.gameCursor() : nullptr;
          if (sprite && !shape) {
            // A frame that requests a sprite without a shape is a drawing
            // failure, not a routing failure: downgrade visibly.
            thumbnailAsr.spriteDrawFailed();
            return true;
          }
          const bool armed = g_cursorTransform.active() && g_cursorTransform.matches(thumbnailAsr.host(),
              thumbnailAsr.gameWindow(), command.pid, thumbnailAsr.clientRect(), map.image, map.visible);
          if (!armed) {
            g_cursorTransform.stop();
            bool captured = sprite ? g_cursorTransform.captureCursor(shape)
                : g_cursorTransform.captureCursorWithoutShape();
            if (!captured) {
              // Shape capture is part of the sprite drawing, not routing: still
              // arm the transform with no captured shape and let the draw path
              // downgrade visibly if it cannot draw.
              captured = g_cursorTransform.captureCursorWithoutShape();
            }
            if (!captured) {
              warning("could not capture the game cursor; stopping the thumbnail block");
              thumbnailAsr.reset();
              thumbnailActive = false;
              return false;
            }
            if (!g_cursorTransform.arm(thumbnailAsr.host(), thumbnailAsr.gameWindow(), command.pid,
                    thumbnailAsr.clientRect(), map.image, map.visible, CursorTransform::RestoreMode::Asr)) {
              warning("scaled cursor transform could not start; stopping the thumbnail block");
              thumbnailAsr.reset();
              thumbnailActive = false;
              return false;
            }
          }
          // The sprite is a drawing of the game's shape: empty while the game
          // wants no pointer, and it never interrupts the warp above. Draw the
          // sprite first, then install or release the host blank. A conversion
          // or draw failure downgrades the display and keeps routing alive.
          if (!g_cursorTransform.drawSprite(shape, sprite)) {
            thumbnailAsr.spriteDrawFailed();
            return true;
          }
          thumbnailAsr.applyDrawnCursor();
          return true;
        };
        const bool warped = keepWarped();
        thumbnailAsr.setWarpedPointer(warped);
        if (!warped && g_cursorTransform.active()) g_cursorTransform.stop();
        if (thumbnailActive) {
          if (!activeAnnounced) { statusLine("ACTIVE " + std::to_string(command.pid) + " ASR"); activeAnnounced = true; }
          messageAwareDelay(10);
        } else {
          if (activeAnnounced) { statusLine("IDLE"); activeAnnounced = false; }
          messageAwareDelay(20);
        }
        continue;
      }
      asrGraphicsReset = false;

      auto now = std::chrono::steady_clock::now();
      if (now >= nextForegroundCheck) {
        nextForegroundCheck = now + std::chrono::milliseconds(100);
        HWND foreground = matchingForeground(command.pid);
        if (foreground != activeWindow) { resetActive(); activeWindow = foreground; }
      }
      if (!activeWindow) {
        hideOverlay();
        runtime.resetGraphics(); lastBounds = {};
        messageAwareDelay(100); continue;
      }
      try {
        // decideCapture never selects Desktop Duplication for SCALE, so a SCALE
        // command here means the resolver invariant is broken; it is no longer
        // a supported route. SET and ASR keep the legacy desktop route.
        const bool windowScale = command.scale;
        runtime.captureDecision = windowScale ? scaleCapture : legacyCapture;
        if (!windowScale && legacyCapture.fallback && !legacyCaptureFallbackReported) {
          legacyCaptureFallbackReported = true;
          warning("CAPTURE requested=wgc applied=dda reason=legacy-set-has-no-window-capture; the legacy SET route is desktop-scoped");
        }
        if (windowScale && (!processCreationMatches(command.pid, command.expectedCreation) || !sameProcessSession(command.pid))) {
          resetActive(); runtime.resetGraphics(); lastBounds = {};
          warning("window scaling target identity ended or changed; waiting for a fresh target selection");
          messageAwareDelay(200); continue;
        }
        if (!runtime.usesMonitor(activeWindow)) {
          hideOverlay();
          runtime.resetGraphics();
          runtime.initializeDevice(activeWindow);
          statusLine(windowScale
              ? "INFO Desktop Duplication active on Intel Arc output; SCALE frames are desktop-scoped"
              : "INFO Desktop Duplication active on Intel Arc output; pointer shape may be composed by Windows separately");
        }
        RECT cropBounds = windowScale || command.asr ? clientScreenBounds(activeWindow) : visibleBounds(activeWindow);
        RECT clipped{
          (std::max)(cropBounds.left, runtime.outputBounds.left),
          (std::max)(cropBounds.top, runtime.outputBounds.top),
          (std::min)(cropBounds.right, runtime.outputBounds.right),
          (std::min)(cropBounds.bottom, runtime.outputBounds.bottom)
        };
        const LONG outputWidth = runtime.outputBounds.right - runtime.outputBounds.left;
        const LONG outputHeight = runtime.outputBounds.bottom - runtime.outputBounds.top;
        const LONG requestedWidth = cropBounds.right - cropBounds.left;
        const LONG requestedHeight = cropBounds.bottom - cropBounds.top;
        if (windowScale || command.asr) {
          if (requestedWidth <= 0 || requestedHeight <= 0 || !rectEqual(clipped, cropBounds)) {
            hideOverlay(); lastBounds = {};
            warning(windowScale ? "selected window must be fully visible on one display"
                : "ASR requires a client area smaller than and fully contained within the output; waiting for an eligible windowed game");
            messageAwareDelay(windowScale ? 150 : 250);
            continue;
          }
          if (command.asr && (requestedWidth >= outputWidth || requestedHeight >= outputHeight)) {
            hideOverlay(); lastBounds = {};
            warning("upscaling requires a window smaller than the output display");
            messageAwareDelay(150);
            continue;
          }
        }
        if (clipped.right <= clipped.left || clipped.bottom <= clipped.top) {
          hideOverlay();
          messageAwareDelay(100);
          continue;
        }
        RECT overlayBounds = command.asr ? runtime.outputBounds : clipped;
        runtime.updateSourceGeometry(cropBounds);
        if (!runtime.overlay || !rectEqual(overlayBounds, lastBounds) || runtime.asrMode != command.asr) {
          hideOverlay();
          // Desktop Duplication paces the loop through AcquireNextFrame, so no
          // capture waitable is requested from the presenter on this route.
          runtime.createOverlay(overlayBounds, activeWindow, command.asr);
          runtime.asrMode = command.asr;
          lastBounds = overlayBounds;
        }
        if (windowScale) {
          if (command.asr) {
            if (g_asrFill == ThumbnailFill::Cover && !asrFillCoverReported) {
              asrFillCoverReported = true;
              warning("--asr-fill=cover is only exact on the DWM thumbnail route; window capture keeps fit geometry");
            }
            const ThumbnailPointerMap asrMap = ThumbnailPointerMap::fill(gpuAsrFill(), runtime.outputBounds, cropBounds);
            runtime.viewport = outputLocalRect(asrMap.image, runtime.outputBounds);
            // The transformed physical pointer resides inside the original
            // source window, which can lie outside the enlarged image.
            runtime.setOverlayHitRegion(outputLocalRect(asrMap.asrHostRegion(cropBounds), runtime.outputBounds));
            g_mouse.game = activeWindow; g_mouse.gamePid = command.pid; g_mouse.viewport = asrMap.image;
            g_mouse.visible = asrMap.visible; g_mouse.source = cropBounds;
            g_mouse.sourceWidth = static_cast<UINT>(requestedWidth); g_mouse.sourceHeight = static_cast<UINT>(requestedHeight);
            g_combinedAsrCursor.updateGeometry(asrMap, cropBounds);
            if (g_cursorTransform.active() && !g_cursorTransform.matches(runtime.overlay, activeWindow, command.pid, cropBounds, g_mouse.viewport, asrMap.visible))
              g_cursorTransform.stop();
          } else {
            runtime.viewport = RECT{0, 0, static_cast<LONG>(runtime.width), static_cast<LONG>(runtime.height)};
            g_mouse.game = nullptr; g_mouse.gamePid = 0; g_mouse.viewport = {}; g_mouse.visible = {}; g_mouse.source = {};
            g_mouse.sourceWidth = g_mouse.sourceHeight = 0;
          }
        } else if (command.asr) {
          const ThumbnailPointerMap asrMap = ThumbnailPointerMap::fill(gpuAsrFill(), runtime.outputBounds, cropBounds);
          runtime.viewport = outputLocalRect(asrMap.image, runtime.outputBounds);
          runtime.setOverlayHitRegion(outputLocalRect(asrMap.asrHostRegion(cropBounds), runtime.outputBounds));
          g_mouse.game = activeWindow; g_mouse.gamePid = command.pid; g_mouse.viewport = asrMap.image;
          g_mouse.visible = asrMap.visible; g_mouse.source = cropBounds;
          g_mouse.sourceWidth = static_cast<UINT>(requestedWidth); g_mouse.sourceHeight = static_cast<UINT>(requestedHeight);
          g_combinedAsrCursor.updateGeometry(asrMap, cropBounds);
        }
        const auto announceActive = [&]() {
          if (activeAnnounced || !runtime.overlayVisible) return;
          statusLine("ACTIVE " + std::to_string(command.pid) + (windowScale ? " SCALE" : command.asr ? " ASR" : ""));
          activeAnnounced = true;
        };
        // AIS still owns the transformed pointer on the desktop route; arming
        // happens after the overlay is shown, exactly like the window route.
        const auto showPresentedOverlay = [&]() -> bool {
          runtime.showOverlay();
          if (windowScale && command.asr && !g_cursorTransform.active()
              && !g_cursorTransform.arm(runtime.overlay, activeWindow, command.pid, cropBounds, g_mouse.viewport,
                  {}, CursorTransform::RestoreMode::Asr)) {
            warning("scaled cursor transform could not start; stopping the selected window overlay");
            return false;
          }
          announceActive();
          return true;
        };
        DXGI_OUTDUPL_FRAME_INFO frameInfo{};
        ComPtr<IDXGIResource> resource;
        const long long acquireStart = runtime.ddaCadenceEnabled ? Runtime::qpc() : 0;
        HRESULT acquireHr = runtime.duplication->AcquireNextFrame(0, &frameInfo, &resource);
        if (runtime.ddaCadenceEnabled) runtime.noteDdaAcquire(acquireStart, Runtime::qpc(), acquireHr);
        if (acquireHr == DXGI_ERROR_WAIT_TIMEOUT) {
          if (runtime.presentationPending) {
            const bool presented = runtime.presentOverlay();
            if (presented && !showPresentedOverlay()) { hideOverlay(); messageAwareDelay(500); continue; }
          }
          const long long idleStart = runtime.ddaCadenceEnabled ? Runtime::qpc() : 0;
          waitForMessages(2);
          if (runtime.ddaCadenceEnabled) runtime.noteDdaIdleWait(idleStart, Runtime::qpc());
          continue;
        }
        if (acquireHr == DXGI_ERROR_ACCESS_LOST) {
          warning("Desktop Duplication access was lost; releasing output and retrying shortly");
          hideOverlay(); runtime.resetGraphics(); lastBounds = {};
          messageAwareDelay(500);
          continue;
        }
        if (FAILED(acquireHr)) throw hresult_error(acquireHr, L"AcquireNextFrame failed");
        struct FrameRelease {
          IDXGIOutputDuplication* duplication;
          void release() { if (duplication) { duplication->ReleaseFrame(); duplication = nullptr; } }
          ~FrameRelease() { release(); }
        } frameRelease{runtime.duplication.Get()};
        if (frameInfo.LastPresentTime.QuadPart == 0 && !runtime.sourceRefreshPending) {
          if (runtime.presentationPending) {
            const bool presented = runtime.presentOverlay();
            if (presented && !showPresentedOverlay()) { hideOverlay(); messageAwareDelay(500); continue; }
          }
          continue;
        }
        bool processingFailed = false;
        bool presented = false;
        try {
          ComPtr<ID3D11Texture2D> desktop;
          HRESULT hr = resource.As(&desktop);
          if (FAILED(hr)) throw hresult_error(hr, L"Query duplicated desktop texture failed");
          D3D11_TEXTURE2D_DESC desktopDesc{}; desktop->GetDesc(&desktopDesc);
          if (outputWidth <= 0 || outputHeight <= 0 || desktopDesc.Width != static_cast<UINT>(outputWidth) || desktopDesc.Height != static_cast<UINT>(outputHeight))
            throw hresult_error(E_INVALIDARG, L"Rotated or mismatched output dimensions are not supported; refusing to render a misaligned crop");
          const UINT left = static_cast<UINT>(clipped.left - runtime.outputBounds.left);
          const UINT top = static_cast<UINT>(clipped.top - runtime.outputBounds.top);
          const UINT cropWidth = static_cast<UINT>(clipped.right - clipped.left);
          const UINT cropHeight = static_cast<UINT>(clipped.bottom - clipped.top);
          if (!runtime.cropTexture || runtime.sourceWidth != cropWidth || runtime.sourceHeight != cropHeight || runtime.cropFormat != desktopDesc.Format) {
            runtime.cropSrv.Reset(); runtime.cropTexture.Reset();
            D3D11_TEXTURE2D_DESC cropDesc = desktopDesc;
            cropDesc.Width = cropWidth; cropDesc.Height = cropHeight; cropDesc.MipLevels = 1; cropDesc.ArraySize = 1;
            cropDesc.SampleDesc.Count = 1; cropDesc.SampleDesc.Quality = 0; cropDesc.Usage = D3D11_USAGE_DEFAULT;
            cropDesc.BindFlags = D3D11_BIND_SHADER_RESOURCE; cropDesc.MiscFlags = 0; cropDesc.CPUAccessFlags = 0;
            if (FAILED(hr = runtime.device->CreateTexture2D(&cropDesc, nullptr, &runtime.cropTexture))) throw hresult_error(hr, L"Create cropped desktop texture failed");
            D3D11_SHADER_RESOURCE_VIEW_DESC view{}; view.Format = desktopDesc.Format;
            view.ViewDimension = D3D11_SRV_DIMENSION_TEXTURE2D; view.Texture2D.MipLevels = 1;
            if (FAILED(hr = runtime.device->CreateShaderResourceView(runtime.cropTexture.Get(), &view, &runtime.cropSrv))) throw hresult_error(hr, L"CreateShaderResourceView failed");
            runtime.cropFormat = desktopDesc.Format;
            runtime.sourceWidth = cropWidth; runtime.sourceHeight = cropHeight;
          }
          D3D11_BOX box{left, top, 0, left + cropWidth, top + cropHeight, 1};
          runtime.context->CopySubresourceRegion(runtime.cropTexture.Get(), 0, 0, 0, 0, desktop.Get(), 0, &box);
          // The duplicated frame is only the copy source. Release it before any
          // shader work or the blocking present so the desktop can hand the
          // next frame over; FrameRelease still covers every earlier exit path
          // and release() is a no-op from here on.
          frameRelease.release();
          runtime.sourceRefreshPending = false;
          // The desktop crop already sits in cropTexture, so the shared FSR1
          // passes run without a second copy.
          if (windowScale) presented = runtime.renderPreparedFrame(cropWidth, cropHeight, command.asr, command.percent);
          else if (command.asr) presented = runtime.renderASR(runtime.cropTexture.Get(), cropWidth, cropHeight);
          else presented = runtime.render(runtime.cropTexture.Get(), cropWidth, cropHeight, command.percent);
          if (presented) {
            const bool needsCursorArm = windowScale && command.asr && !g_cursorTransform.active();
            if (needsCursorArm && !g_cursorTransform.captureCursor()) {
              warning("could not capture the game cursor; stopping the selected window overlay");
              hideOverlay(); messageAwareDelay(500); continue;
            }
            if (!showPresentedOverlay()) messageAwareDelay(500);
          }
        } catch (const hresult_error& e) {
          warning("desktop frame processing failed (HRESULT " + std::to_string(static_cast<unsigned long>(e.code().value)) + "): " + to_string(e.message()));
          hideOverlay(); lastBounds = {};
          processingFailed = true;
        }
        if (processingFailed) messageAwareDelay(500);
      } catch (const hresult_error& e) {
        warning("Desktop Duplication setup failed (HRESULT " + std::to_string(static_cast<unsigned long>(e.code().value)) + "): " + to_string(e.message()));
        hideOverlay(); runtime.resetGraphics(); lastBounds = {};
        messageAwareDelay(500);
      }
    }
  } catch (...) {
    resetActive();
    throw;
  }
  runtime.reportDdaCadence();
  resetActive();
  g_mouseDispatcher.stop();
  CloseHandle(captureFrameEvent);
}

} // namespace

int wmain(int argc, wchar_t** argv) {
  try {
    g_mainThreadId.store(GetCurrentThreadId());
    if (argc == 2 && std::wstring_view(argv[1]) == L"--help") {
      std::wcout << L"ArcPower.ScreenSharpen: stdin commands SCALE <pid> <creation-filetime> <0|1> <0-100>, SET <pid> <0-100>, ASR <...>, or STOP. Test probes: --probe-command-parser, --probe-mouse-mapping, --probe-mouse-dispatcher, --probe-cursor-transform, --probe-combined-cursor, --probe-combined-hit-region, --probe-combined-gesture, --probe-fsr-shader, --probe-fsr-compute, --probe-capture-pacing, --probe-capture-timing, --probe-wgc-release, --probe-newest-frame, --probe-present-cadence, --probe-tick-plan, --probe-presenter-selection, --probe-gpu-priority, --probe-direct-sample, --probe-log-timestamp, --probe-dda-cadence, --probe-dwm-fill.\n";
      std::wcout << L"Presenter: --presenter=<auto|legacy|flip>. Default auto and legacy both use the shipped legacy composition presenter. flip is an explicit, diagnostic-only opt-in for measurement work and is never selected by default, by ARC_POWER_PRESENTER, or by any fallback path. It is not shippable: cross-process click-through is not demonstrated (HTTRANSPARENT forwards hit-tests only within the owning thread), Present(0,0) blocks the same thread as the message pump and teardown, and measured pacing was identical to legacy. ARC_POWER_PRESENTER accepts only auto|legacy; the CLI flag wins.\n";
      std::wcout << L"Capture (SCALE/AIS path): --capture=<auto|wgc|dda>. ARC_POWER_CAPTURE sets the same value; the CLI flag wins. Default auto: Windows.Graphics.Capture for SCALE. dda is refused for SCALE: Desktop Duplication starves the game's presentation path and has reproduced a GPU crash on Intel Arc, so a SCALE run warns once and uses Windows.Graphics.Capture. The legacy SET verb still uses DXGI Desktop Duplication, where dda is unchanged. An unknown value warns and behaves as auto. INFO PRESENTER reports capture=<none|wgc|dda>: none is the overlay-only diagnostic cell, which starts no capture. An unhonoured request adds captureRequested= and captureReason=.\n";
      std::wcout << L"Presenter probe (diagnostic, fixed duration, no stdin): --probe-presenter=<capture-only|overlay-only|both> --target-pid=<pid> [--probe-seconds=<1..86400>] [--probe-geometry=<client|output>] [--probe-pattern=<static|animated>] [--probe-affinity=<on|off>]\n";
      std::wcout << L"  capture-only: capture and the GPU pass run; the output window is created and stays hidden with SW_HIDE, so it holds no plane; nothing is presented and each admitted frame counts as abandoned.\n";
      std::wcout << L"  overlay-only:  no capture; the overlay content is generated synthetically (static|animated), shown and presented, paced only by the composition waitable.\n";
      std::wcout << L"  both:          capture plus a shown, presented overlay (the full helper path).\n";
      std::wcout << L"  --probe-affinity=off skips SetWindowDisplayAffinity(WDA_EXCLUDEFROMCAPTURE), leaving the surface capturable.\n";
      std::wcout << L"  Report lines: INFO PRESENTER path=<..>, INFO PROBE cell=<..> (start and exit), INFO CAPTURE_SUMMARY with abandoned, presentStillDrawing, presentFailures, presentOccluded, superseded, presentedFps and softwareAdmissionDepthMax (software admission depth, not DXGI queue depth). An incompatible --capture request marks the cell invalid (complete=0) instead of relabelling it; overlay-only reports capture=none. While the probe runs it emits the periodic INFO CAPTURE_SUMMARY/INFO COMPOSITION lines; with ARC_POWER_CAPTURE_STATS=1 (off by default) the summary also prints INFO CAPTURE_TIMING min/median/p95/p99/max/count for selectedSourceTimestampGap, captureAgeAtRender, renderAndPresentCpu and acceptedSubmissionGap, the same env-gated timing lines the standalone stdin SCALE route prints.\n";
      std::wcout << L"Presenter tuning (diagnostic, legacy + WGC path only): --frame-latency=<1|2> (ARC_POWER_FRAME_LATENCY, default 2) calls SetMaximumFrameLatency on the legacy swap chain and verifies it with GetMaximumFrameLatency; --newest-only=<0|1> (ARC_POWER_NEWEST_ONLY, default 0) drains every queued capture and renders only the newest, counting each replaced frame as superseded. The CLI wins over the environment; an invalid value warns and uses the default. INFO PRESENTER reports latency=<n> waitable=<true|false> newestOnly=<0|1> cadence=<source|display|tick>, and INFO CAPTURE_SUMMARY reports superseded=<n> (never abandoned), duplicatePresents=<n> and cadence=<source|display|tick>.\n";
      std::wcout << L"Present cadence (diagnostic, legacy + WGC path only): --present-cadence=<source|display|tick> (ARC_POWER_PRESENT_CADENCE, default source) and --present-min-ticks=<1|2> (ARC_POWER_PRESENT_MIN_TICKS, default 2 for tick mode). source presents one image per captured frame (today's behaviour, unchanged). display keeps the shader proportional to real captures but presents on every frame-latency-waitable tick, re-presenting the already-sharpened texture when no new capture arrived; such a tick is counted in duplicatePresents=, never in superseded=, abandoned= or renders=. A new capture replaces an unrendered one and counts in superseded=. tick is a flag-gated Windows 11 (build 22000+) compositor-clock experiment: it dynamically loads DCompositionWaitForCompositorClock from dcomp.dll (no hard import), drains/stages the newest capture before waiting, renders and flushes ahead of the tick, and presents at most one GPU-submitted new frame per compositor tick subject to --present-min-ticks (GPU-submitted ordering: DXGI flip/DComp queue ordering completes the flushed render before display; the GPU event query is diagnostic only and never blocks Present). It never re-presents the same sharpened frame (duplicatePresents=0) and skips a tick rather than presenting incomplete/stale work. Occlusion (STATUS_GRAPHICS_PRESENT_OCCLUDED) is skipped without busy-spinning; messages are pumped while waiting. Windows 10, a missing dcomp export or a failed clock wait falls back to source with a report line. INFO PRESENTER and INFO CAPTURE_SUMMARY report cadence=tick minTicks=<n> clock=<compositor|unavailable> and fallback=<reason> when present; source reporting is byte-identical. The CLI wins over the environment; an invalid value warns and uses the default. DDA and the flip presenter are unaffected. Overlay-only calibration: --probe-presenter=overlay-only --present-cadence=tick --present-min-ticks=2. With ARC_POWER_CAPTURE_STATS=1, tick mode also emits INFO TICK_STATS ticks/tickRate/periodMs/hold reasons/present gaps/render-ready delay/outside-wait work so a pacing loss is explainable; the line never carries fallback=.\n";
      std::wcout << L"Queue/capture diagnostics (off by default, legacy + WGC path only): --present-buffers=<2|3> (ARC_POWER_PRESENT_BUFFERS, default 2) sets and reads back the paced WGC legacy swap-chain BufferCount and reports buffers= in INFO CAPTURE_PRESENT and INFO PRESENTER; --capture-interval-ms=<0..1000> (ARC_POWER_CAPTURE_INTERVAL_MS, default 0) requests MinUpdateInterval and reports INFO CAPTURE_INTERVAL requested100ns/readback100ns/settingValidated. Both warn on an invalid value and keep their defaults. While an overlay is active the helper emits INFO CAPTURE_SUMMARY about every 5 seconds (including pendingReplaced, staleTimeouts, superseded, abandoned, stillDrawing, presentedFps, renders/presents/busy) and INFO COMPOSITION refreshHz/rateCompose/cDXRefresh from DwmGetCompositionTimingInfo. ARC_POWER_CAPTURE_STATS=1 (off by default, WGC path only) adds INFO CAPTURE_TIMING min/median/p95/p99/max/count lines for selectedSourceTimestampGap, captureAgeAtRender, renderAndPresentCpu and acceptedSubmissionGap at each INFO CAPTURE_SUMMARY and at overlay teardown; without it the timing vectors stay empty and output is unchanged.\n";
      std::wcout << L"Capture border (WGC SCALE/AIS path, Windows 11 only): requests GraphicsCaptureAccess Borderless once per process, clears IsBorderRequired and reads it back, logging one INFO CAPTURE_BORDER line with queryHRESULT/accessHRESULT/accessStatus/setHRESULT/getHRESULT/readbackBorderRequired/settingValidated. Windows 10 lacks IGraphicsCaptureSession3 and keeps the OS border while capture continues unchanged. The readback validates the property, not the visuals: if Windows 11 Settings > Privacy & security > Screenshot borders is disabled, the border stays.\n";
      std::wcout << L"Log timestamps (diagnostic only): the prefix is enabled solely by the explicit --log-timestamps CLI flag, e.g. [12:34:56.789 +1234ms] READY screen-sharpen-v1. ARC_POWER_LOG_TIMESTAMPS is ignored: a managed app launch inherits the app's environment and must never be able to prefix the READY/ACTIVE/IDLE protocol records. Without the flag the output stays byte-identical.\n";
      std::wcout << L"DDA cadence probe (opt-in, inert by default): set ARC_POWER_DDA_CADENCE=1 on a Desktop Duplication run to print INFO DDA_CADENCE at STOP with acquisitionsPerSecond, acquireCallMs, idleWaitMs, presentBlockMs and blockedPercent. It does not change the cadence; use it to judge a future 10-16 ms cadence from a live run.\n";
      std::wcout << L"ASR fill: --asr-fill=<fit|stretch|cover> (ARC_POWER_ASR_FILL, default stretch) selects how the game's client image fills the output. fit letterboxes (1.2x for 1440x900 into 1080p). stretch maps the client onto the whole output, 4/3 by 6/5 for that source (11.1% anisotropy), with no bars. cover scales uniformly by 4/3 into a 1920x1200 image at y=-60, so client rows [45,855) are visible and the rest is cropped. One geometry supplies the DWM destination, the host input region, the message map and the enlarged pointer sprite; the CLI wins over the environment and an invalid value warns and keeps stretch. cover is exact only on the DWM thumbnail route: window capture keeps fit geometry and warns once.\n";
      std::wcout << L"GPU priority (diagnostic, off by default): --gpu-priority=<spec> (ARC_POWER_GPU_PRIORITY, default off) applies helper GPU scheduling priority right after device creation when --gpu-priority-scope=all (default). rel:<n> (-7..7) calls IDXGIDevice::SetGPUThreadPriority(n); abs:<n> (16..29 soft realtime; 30 = hard realtime and 31 = internal use, both rejected) calls SetGPUThreadPriority(0x40000000 | n), bit 30 being the absolute-priority flag (D3DKMT_SETCONTEXTSCHEDULINGPRIORITY_ABSOLUTE, Windows 10+); proc:high|proc:realtime calls SetPriorityClass on the helper process (realtime may fail without privilege; process-class tokens raise the process CPU scheduling class, while no SetThreadPriority is called). Tokens are comma-separated (e.g. proc:high,abs:16); rel and abs are mutually exclusive. CLI wins over the environment, and an exact empty --gpu-priority= is present as off/source=cli and overrides the environment; unknown, duplicate or out-of-range tokens warn and use off, never fatal. --gpu-priority-scope=<all|render> (ARC_POWER_GPU_PRIORITY_SCOPE, default all; CLI > env > default; invalid warns and uses all) selects when a rel/abs GPU token applies: all applies it once at device init (original behaviour); render defers it to the shared renderPreparedFrame path (WGC source/display/tick and SCALE), boosting before the render submission, waiting up to 50 ms for an event query while boosted, then restoring the init baseline priority before Present/capture (and on timeout/failure/teardown). Process-class tokens are process-wide and stay init-once under both scopes; legacy SET render()/renderASR() routes stay at baseline GPU priority under scope=render. INFO GPU_PRIORITY requested=... applied=... hr=... gpuThreadPriority=<readback> processPriorityClass=<readback> source=<cli|env|default> processHr=... scope=<all|render> is logged on every device init including requested=off; under scope=render the init line reports applied= for the init components only (GPU deferred, boost/restore failures counted in INFO CAPTURE_SUMMARY gpuPriorityScope=render gpuPriorityBoosts/.../gpuPriorityRenderTimeouts). API failure warns once and leaves the affected priority unchanged (a device-query failure leaves GPU priority unchanged while process tokens may still apply). Default off leaves GPU/process scheduling unchanged; the regular INFO GPU_PRIORITY line is still logged at device init.\n";
      std::wcout << L"Direct sample (diagnostic, off by default, WGC AIS-only DirectRcasPs path only): --direct-sample=<0|1> (bare --direct-sample means 1) or ARC_POWER_DIRECT_SAMPLE, default off; CLI wins over the environment and an invalid value warns and uses the default 0, never fatal. When enabled and the render is the AIS-only no-upscale sharpness>0 DirectRcasPs path, the WGC capture texture is bound directly as the RCAS SRV with the client crop origin and size passed in outputViewportOrigin (xy origin, zw size); the shader offsets Loads into the WGC frame and returns zero outside the crop so parity with the pre-cropped copy path is preserved, and the full-frame WGC-to-cropTexture CopySubresourceRegion is skipped. The WGC frame stays held in the existing 2-slot release ring until an event query ended after the RCAS draw completes (flushed before Present), so the 3-buffer WGC pool is never starved. Compute EASU/RCAS upscale, SET/DDA, ASR and combined cursor routes are unchanged. If the capture SRV cannot be created or the crop/render geometry does not match, the helper warns once and falls back to the existing copy path. INFO PRESENTER and INFO CAPTURE_SUMMARY append directSample=1 only when enabled; CAPTURE_SUMMARY also appends directSampleRenders=<n> directSampleFallbacks=<n>; flag-off output is unchanged. --probe-direct-sample is a headless WARP probe pinning the parser, crop parity, hold/release ordering and fallback.\n";
      std::wcout << L"DWM fill probe (diagnostic, self-contained windows, no game): --probe-dwm-fill creates a patterned 1440x900 source and a full-output host, registers a thumbnail to the whole output, reads the host's own pixels back from the screen and prints INFO DWM_FILL with the measured column/row spacing and first line, plus whether the mapping is stretched, letterboxed or cropped.\n";
      return 0;
    }
    if (argc == 2 && std::wstring_view(argv[1]) == L"--probe-command-parser") return nativeCommandParserProbe() ? 0 : 1;
    if (argc == 2 && std::wstring_view(argv[1]) == L"--probe-log-timestamp") return nativeLogTimestampProbe() ? 0 : 1;
    if (argc == 2 && std::wstring_view(argv[1]) == L"--probe-dda-cadence") return nativeDdaCadenceProbe() ? 0 : 1;
    if (argc == 2 && std::wstring_view(argv[1]) == L"--probe-capture-pacing") return nativeCapturePacingProbe() ? 0 : 1;
    if (argc == 2 && std::wstring_view(argv[1]) == L"--probe-capture-timing") return nativeCaptureTimingProbe() ? 0 : 1;
    if (argc == 2 && std::wstring_view(argv[1]) == L"--probe-wgc-release") return nativeWgcReleaseProbe() ? 0 : 1;
    if (argc == 2 && std::wstring_view(argv[1]) == L"--probe-newest-frame") return nativeNewestFrameProbe() ? 0 : 1;
    if (argc == 2 && std::wstring_view(argv[1]) == L"--probe-present-cadence") return nativePresentCadenceProbe() ? 0 : 1;
    if (argc == 2 && std::wstring_view(argv[1]) == L"--probe-tick-plan") return nativeTickPlanProbe() ? 0 : 1;
    if (argc == 2 && std::wstring_view(argv[1]) == L"--probe-mouse-mapping") return nativeMouseMappingProbe() ? 0 : 1;
    if (argc == 2 && std::wstring_view(argv[1]) == L"--probe-cursor-transform") return CursorTransform::probe() && thumbnailCursorProbe() ? 0 : 1;
    if (argc == 2 && std::wstring_view(argv[1]) == L"--probe-combined-cursor") return combinedCursorPolicyProbe() ? 0 : 1;
    if (argc == 2 && std::wstring_view(argv[1]) == L"--probe-combined-hit-region") return combinedHitRegionProbe() ? 0 : 1;
    if (argc == 2 && std::wstring_view(argv[1]) == L"--probe-combined-gesture") return combinedGestureProbe() ? 0 : 1;
    if (argc == 2 && std::wstring_view(argv[1]) == L"--probe-mouse-dispatcher") return nativeMouseDispatcherProbe() ? 0 : 1;
    if (argc == 2 && std::wstring_view(argv[1]) == L"--probe-fsr-shader") return fsrShaderCompileProbe() ? 0 : 1;
    if (argc == 2 && std::wstring_view(argv[1]) == L"--probe-fsr-compute") return fsrComputeProbe() ? 0 : 1;
    if (argc == 2 && std::wstring_view(argv[1]) == L"--probe-presenter-selection") return nativePresenterSelectionProbe() ? 0 : 1;
    if (argc == 2 && std::wstring_view(argv[1]) == L"--probe-gpu-priority") return nativeGpuPriorityProbe() ? 0 : 1;
    if (argc == 2 && std::wstring_view(argv[1]) == L"--probe-direct-sample") return nativeDirectSampleProbe() ? 0 : 1;
    if (!SetProcessDpiAwarenessContext(DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2)) {
      DWORD dpiError = GetLastError();
      DWORD failure = dpiError;
      DPI_AWARENESS_CONTEXT currentContext = GetThreadDpiAwarenessContext();
      const bool alreadyPerMonitorAware =
          AreDpiAwarenessContextsEqual(currentContext, DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2)
          || AreDpiAwarenessContextsEqual(currentContext, DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE);
      bool dpiReady = dpiError == ERROR_ACCESS_DENIED && alreadyPerMonitorAware;
      if (!dpiReady && dpiError == ERROR_INVALID_PARAMETER) {
        // Per-monitor V2 was added after the earliest Windows 10 release this
        // helper can run on. Fall back only to per-monitor awareness.
        dpiReady = SetProcessDpiAwarenessContext(DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE) != FALSE;
        if (!dpiReady) {
          failure = GetLastError();
          if (failure == ERROR_ACCESS_DENIED) {
            currentContext = GetThreadDpiAwarenessContext();
            dpiReady = AreDpiAwarenessContextsEqual(currentContext, DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE);
          }
        }
      }
      if (!dpiReady) {
        error("unable to enable per-monitor DPI awareness (Win32 " + std::to_string(failure) + ")");
        return 2;
      }
    }
    // The DWM fill probe composes real windows, so it runs only after the
    // process is per-monitor-v2 aware: its screen coordinates are physical.
    if (argc == 2 && std::wstring_view(argv[1]) == L"--probe-dwm-fill") return nativeDwmFillProbe() ? 0 : 1;

    // Timestamp prefixes require the explicit CLI flag. The environment is
    // never consulted, so a managed app launch cannot prefix protocol records.
    for (int index = 1; index < argc; ++index) {
      if (std::wstring_view(argv[index]) == L"--log-timestamps") g_logTimestampsEnabled = true;
    }

    // Presenter precedence: --presenter wins over ARC_POWER_PRESENTER, which
    // wins over the default auto. An invalid CLI value is fatal; an invalid
    // environment value (including flip, which is CLI-only) is reported and
    // ignored.
    std::string cliPresenter;
    bool cliPresenterPresent = false;
    for (int index = 1; index < argc; ++index) {
      std::wstring_view value;
      if (probeValue(std::wstring_view(argv[index]), L"--presenter=", value)) {
        cliPresenter.assign(value.begin(), value.end());
        cliPresenterPresent = true;
      }
    }
    const std::string envPresenter = presenterEnvironmentValue();
    const PresenterChoice presenterSetting =
        presenterChoice(cliPresenter, cliPresenterPresent, envPresenter, !envPresenter.empty());
    if (!presenterSetting.valid) {
      if (cliPresenterPresent) { error("--presenter expects auto|legacy|flip"); return 2; }
      warning("ARC_POWER_PRESENTER expects auto|legacy; flip is CLI-only; using the legacy default");
    }
    g_presenterPreference = presenterSetting.valid ? presenterSetting.preference : PresenterPreference::Auto;

    // Capture precedence: --capture wins over ARC_POWER_CAPTURE, which wins
    // over the default auto. Unlike the presenter, an unknown value is never
    // fatal: it warns and behaves as auto.
    std::string cliCapture;
    bool cliCapturePresent = false;
    for (int index = 1; index < argc; ++index) {
      std::wstring_view value;
      if (probeValue(std::wstring_view(argv[index]), L"--capture=", value)) {
        cliCapture.assign(value.begin(), value.end());
        cliCapturePresent = true;
      }
    }
    const std::string envCapture = captureEnvironmentValue();
    const CaptureChoice captureSetting =
        captureChoice(cliCapture, cliCapturePresent, envCapture, !envCapture.empty());
    if (!captureSetting.valid) {
      warning(cliCapturePresent ? "--capture expects auto|wgc|dda; using auto"
          : "ARC_POWER_CAPTURE expects auto|wgc|dda; using auto");
    }
    g_capturePreference = captureSetting.valid ? captureSetting.preference : CapturePreference::Auto;

    // Frame-latency and newest-only share the same precedence rule: CLI, then
    // environment, then the default. Unlike a bad presenter value, a bad value
    // here is never fatal: it warns and falls back to the default.
    std::string cliFrameLatency;
    bool cliFrameLatencyPresent = false;
    for (int index = 1; index < argc; ++index) {
      std::wstring_view value;
      if (probeValue(std::wstring_view(argv[index]), L"--frame-latency=", value)) {
        cliFrameLatency.assign(value.begin(), value.end());
        cliFrameLatencyPresent = true;
      }
    }
    const std::string envFrameLatency = environmentText(L"ARC_POWER_FRAME_LATENCY");
    const FrameLatencyChoice frameLatencySetting = frameLatencyChoice(
        cliFrameLatency, cliFrameLatencyPresent, envFrameLatency, !envFrameLatency.empty());
    if (!frameLatencySetting.valid) warning(frameLatencyWarningText(cliFrameLatencyPresent));
    g_frameLatency = frameLatencySetting.valid ? frameLatencySetting.latency : kDefaultFrameLatency;

    std::string cliNewestOnly;
    bool cliNewestOnlyPresent = false;
    for (int index = 1; index < argc; ++index) {
      std::wstring_view value;
      if (probeValue(std::wstring_view(argv[index]), L"--newest-only=", value)) {
        cliNewestOnly.assign(value.begin(), value.end());
        cliNewestOnlyPresent = true;
      }
    }
    const std::string envNewestOnly = environmentText(L"ARC_POWER_NEWEST_ONLY");
    const NewestOnlyChoice newestOnlySetting = newestOnlyChoice(
        cliNewestOnly, cliNewestOnlyPresent, envNewestOnly, !envNewestOnly.empty());
    if (!newestOnlySetting.valid) warning(newestOnlyWarningText(cliNewestOnlyPresent));
    g_newestOnly = newestOnlySetting.valid ? newestOnlySetting.newestOnly : kDefaultNewestOnly;

    // --direct-sample: diagnostic WGC AIS-only DirectRcasPs lever; default
    // off, CLI > environment > default, invalid warns and uses off.
    std::string cliDirectSample;
    bool cliDirectSamplePresent = false;
    parseDirectSampleArguments(argc, argv, cliDirectSample, cliDirectSamplePresent);
    const std::string envDirectSample = environmentText(L"ARC_POWER_DIRECT_SAMPLE");
    const DirectSampleChoice directSampleSetting = directSampleChoice(
        cliDirectSample, cliDirectSamplePresent, envDirectSample, !envDirectSample.empty());
    if (!directSampleSetting.valid) warning(directSampleWarningText(cliDirectSamplePresent));
    g_directSample = directSampleSetting.valid ? directSampleSetting.enabled : kDefaultDirectSample;

    std::string cliPresentCadence;
    bool cliPresentCadencePresent = false;
    for (int index = 1; index < argc; ++index) {
      std::wstring_view value;
      if (probeValue(std::wstring_view(argv[index]), L"--present-cadence=", value)) {
        cliPresentCadence.assign(value.begin(), value.end());
        cliPresentCadencePresent = true;
      }
    }
    const std::string envPresentCadence = environmentText(L"ARC_POWER_PRESENT_CADENCE");
    const PresentCadenceChoice presentCadenceSetting = presentCadenceChoice(
        cliPresentCadence, cliPresentCadencePresent, envPresentCadence, !envPresentCadence.empty());
    if (!presentCadenceSetting.valid) warning(presentCadenceWarningText(cliPresentCadencePresent));
    g_presentCadence = presentCadenceSetting.valid ? presentCadenceSetting.cadence : kDefaultPresentCadence;

    // --present-min-ticks: tick-mode quantum; default 2, CLI > env > default.
    std::string cliPresentMinTicks;
    bool cliPresentMinTicksPresent = false;
    for (int index = 1; index < argc; ++index) {
      std::wstring_view value;
      if (probeValue(std::wstring_view(argv[index]), L"--present-min-ticks=", value)) {
        cliPresentMinTicks.assign(value.begin(), value.end());
        cliPresentMinTicksPresent = true;
      }
    }
    const std::string envPresentMinTicks = environmentText(L"ARC_POWER_PRESENT_MIN_TICKS");
    const PresentMinTicksChoice presentMinTicksSetting = presentMinTicksChoice(
        cliPresentMinTicks, cliPresentMinTicksPresent, envPresentMinTicks, !envPresentMinTicks.empty());
    if (!presentMinTicksSetting.valid) warning(presentMinTicksWarningText(cliPresentMinTicksPresent));
    g_presentMinTicks = presentMinTicksSetting.valid ? presentMinTicksSetting.minTicks : kDefaultPresentMinTicks;

    // Tick cadence needs the dynamically loaded Windows 11 compositor clock.
    // Missing API or an older build warns once and behaves as source; the
    // INFO PRESENTER/CAPTURE_SUMMARY lines carry the fallback reason.
    g_compositorClock = resolveCompositorClock();
    if (g_presentCadence == PresentCadence::Tick && !g_compositorClock.supported) {
      warning("PRESENT cadence=tick fallback=source reason=" + std::string(g_compositorClock.reason)
          + " build=" + std::to_string(g_compositorClock.buildNumber));
    }

    // --present-buffers: diagnostic queue-headroom lever; default stays 2.
    std::string cliPresentBuffers;
    bool cliPresentBuffersPresent = false;
    for (int index = 1; index < argc; ++index) {
      std::wstring_view value;
      if (probeValue(std::wstring_view(argv[index]), L"--present-buffers=", value)) {
        cliPresentBuffers.assign(value.begin(), value.end());
        cliPresentBuffersPresent = true;
      }
    }
    const std::string envPresentBuffers = environmentText(L"ARC_POWER_PRESENT_BUFFERS");
    const PresentBuffersChoice presentBuffersSetting = presentBuffersChoice(
        cliPresentBuffers, cliPresentBuffersPresent, envPresentBuffers, !envPresentBuffers.empty());
    if (!presentBuffersSetting.valid) warning(presentBuffersWarningText(cliPresentBuffersPresent));
    g_presentBuffers = presentBuffersSetting.valid ? presentBuffersSetting.buffers : kDefaultPresentBuffers;

    // --capture-interval-ms: diagnostic MinUpdateInterval budget; default 0.
    std::string cliCaptureInterval;
    bool cliCaptureIntervalPresent = false;
    for (int index = 1; index < argc; ++index) {
      std::wstring_view value;
      if (probeValue(std::wstring_view(argv[index]), L"--capture-interval-ms=", value)) {
        cliCaptureInterval.assign(value.begin(), value.end());
        cliCaptureIntervalPresent = true;
      }
    }
    const std::string envCaptureInterval = environmentText(L"ARC_POWER_CAPTURE_INTERVAL_MS");
    const CaptureIntervalChoice captureIntervalSetting = captureIntervalChoice(
        cliCaptureInterval, cliCaptureIntervalPresent, envCaptureInterval, !envCaptureInterval.empty());
    if (!captureIntervalSetting.valid) warning(captureIntervalWarningText(cliCaptureIntervalPresent));
    g_captureIntervalMs = captureIntervalSetting.valid ? captureIntervalSetting.ms : kDefaultCaptureIntervalMs;

    // --gpu-priority: diagnostic helper GPU scheduling priority; default off,
    // CLI > environment > default, invalid/hard-realtime warns and uses off.
    std::string cliGpuPriority;
    bool cliGpuPriorityPresent = false;
    parseGpuPriorityArguments(argc, argv, cliGpuPriority, cliGpuPriorityPresent);
    const std::string envGpuPriority = gpuPriorityEnvironmentValue();
    const GpuPriorityChoice gpuPrioritySetting = gpuPriorityChoice(
        cliGpuPriority, cliGpuPriorityPresent, envGpuPriority, !envGpuPriority.empty());
    if (!gpuPrioritySetting.valid)
      warning(gpuPriorityWarningText(cliGpuPriorityPresent, gpuPrioritySetting.error));
    g_gpuPriorityChoice = gpuPrioritySetting;

    // --gpu-priority-scope: all (default) applies at init; render defers the
    // GPU component to per-render boost/restore. CLI > environment > default;
    // invalid warns and uses all.
    std::string cliGpuPriorityScope;
    bool cliGpuPriorityScopePresent = false;
    parseGpuPriorityScopeArguments(argc, argv, cliGpuPriorityScope, cliGpuPriorityScopePresent);
    const std::string envGpuPriorityScope = gpuPriorityScopeEnvironmentValue();
    const GpuPriorityScopeChoice gpuPriorityScopeSetting = gpuPriorityScopeChoice(
        cliGpuPriorityScope, cliGpuPriorityScopePresent, envGpuPriorityScope, !envGpuPriorityScope.empty());
    if (!gpuPriorityScopeSetting.valid) warning(gpuPriorityScopeWarningText(cliGpuPriorityScopePresent));
    g_gpuPriorityScope = gpuPriorityScopeSetting.scope;

    // --asr-fill: the CLI wins over the environment; a bad value warns and
    // keeps the stretch default instead of failing a managed launch.
    std::string cliAsrFill;
    bool cliAsrFillPresent = false;
    for (int index = 1; index < argc; ++index) {
      std::wstring_view value;
      if (probeValue(std::wstring_view(argv[index]), L"--asr-fill=", value)) {
        cliAsrFill.assign(value.begin(), value.end());
        cliAsrFillPresent = true;
      }
    }
    const std::string envAsrFill = environmentText(L"ARC_POWER_ASR_FILL");
    const AsrFillChoice asrFillSetting =
        asrFillChoice(cliAsrFill, cliAsrFillPresent, envAsrFill, !envAsrFill.empty());
    if (!asrFillSetting.valid) warning(asrFillWarningText(cliAsrFillPresent));
    g_asrFill = asrFillSetting.valid ? asrFillSetting.fill : ThumbnailFill::Stretch;

    ProbeOptions probe{};
    const ProbeParse probeParse = parseProbeArguments(argc, argv, probe);
    if (probeParse == ProbeParse::Invalid) return 2;
    if (probeParse == ProbeParse::Requested) return runPresenterProbe(probe) ? 0 : 2;
    run();
    return 0;
  } catch (const hresult_error& e) {
    error("fatal HRESULT " + std::to_string(static_cast<unsigned long>(e.code().value)) + ": " + to_string(e.message()));
    return 2;
  } catch (const std::exception& e) {
    error(std::string("fatal: ") + e.what());
    return 2;
  } catch (...) {
    error("fatal: unknown native error");
    return 2;
  }
}
