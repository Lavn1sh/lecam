// LeCam User-Mode Windows Virtual Camera (DirectShow Capture Source COM DLL)
// Zero kernel drivers, zero paid signing fees — compatible with Windows 10 & Windows 11 in
// Chrome, Google Meet, Discord, Zoom, Microsoft Teams, and OBS Studio.
//
// Reads lock-free double-buffered 32-bit BGRA frames published by lecam.exe into
// `Local\LeCamVirtualCamSharedMem_v1` (mirrored in `crates/lecam-output/src/vcam_windows.rs`).
//
// Build on Windows (x64 MSVC):
//   cl /std:c++17 /O2 /LD /EHsc /DUNICODE /D_UNICODE lecam_vcam_win.cpp ^
//      /link /DEF:lecam_vcam_win.def ole32.lib oleaut32.lib advapi32.lib strmiids.lib uuid.lib

#define WIN32_LEAN_AND_MEAN
#include <windows.h>
#include <dshow.h>
#include <olectl.h>
#include <ks.h>
#include <ksmedia.h>

#include <atomic>
#include <cstdint>
#include <cstring>
#include <cwchar>
#include <mutex>
#include <string>
#include <thread>
#include <vector>

// {E7A4B920-6C4E-4B18-9F53-8A2C6D14E301}
static const GUID CLSID_LeCamVirtualCam = {
    0xe7a4b920, 0x6c4e, 0x4b18, {0x9f, 0x53, 0x8a, 0x2c, 0x6d, 0x14, 0xe3, 0x01}};

static constexpr wchar_t kClsidStr[] = L"{E7A4B920-6C4E-4B18-9F53-8A2C6D14E301}";
static constexpr wchar_t kFriendlyName[] = L"LeCam Virtual Camera";
static constexpr wchar_t kShmName[] = L"Local\\LeCamVirtualCamSharedMem_v1";

static constexpr uint32_t kShmMagic = 0x4C43414Du; // "LCAM"
static constexpr uint32_t kShmVersion = 1;
static constexpr size_t kShmHeaderBytes = 64;
static constexpr size_t kShmSlotBytes = 8 * 1024 * 1024;
static constexpr size_t kShmTotalBytes = kShmHeaderBytes + kShmSlotBytes * 2;

struct LeCamShmHeader {
    uint32_t magic;
    uint32_t version;
    std::atomic<uint32_t> width;
    std::atomic<uint32_t> height;
    std::atomic<uint32_t> fps;
    std::atomic<uint32_t> pixel_format;
    std::atomic<uint32_t> active_slot;
    std::atomic<uint32_t> is_live;
    std::atomic<uint64_t> frame_seq;
    uint32_t slot_stride;
    uint32_t reserved[5];
};
static_assert(sizeof(LeCamShmHeader) == kShmHeaderBytes, "Header must match Rust VcamShmHeader");

static HMODULE g_module = nullptr;
static std::atomic<long> g_dll_refs{0};

struct VideoPreset {
    int width;
    int height;
    int fps;
};

static constexpr VideoPreset kPresets[] = {
    {1280, 720, 30},
    {1920, 1080, 30},
    {640, 480, 30},
    {1280, 720, 60},
};

static void FreeMediaTypeFields(AM_MEDIA_TYPE& mt) {
    if (mt.cbFormat != 0 && mt.pbFormat != nullptr) {
        CoTaskMemFree(mt.pbFormat);
        mt.cbFormat = 0;
        mt.pbFormat = nullptr;
    }
    if (mt.pUnk != nullptr) {
        mt.pUnk->Release();
        mt.pUnk = nullptr;
    }
}

static HRESULT CopyMediaTypeFields(AM_MEDIA_TYPE* dst, const AM_MEDIA_TYPE* src) {
    if (!dst || !src) return E_POINTER;
    *dst = *src;
    dst->pbFormat = nullptr;
    dst->pUnk = nullptr;
    if (src->cbFormat > 0 && src->pbFormat != nullptr) {
        dst->pbFormat = static_cast<BYTE*>(CoTaskMemAlloc(src->cbFormat));
        if (!dst->pbFormat) return E_OUTOFMEMORY;
        std::memcpy(dst->pbFormat, src->pbFormat, src->cbFormat);
    }
    if (src->pUnk != nullptr) {
        dst->pUnk = src->pUnk;
        dst->pUnk->AddRef();
    }
    return S_OK;
}

static HRESULT InitRgb32MediaType(AM_MEDIA_TYPE* mt, int width, int height, int fps) {
    if (!mt) return E_POINTER;
    std::memset(mt, 0, sizeof(*mt));
    mt->majortype = MEDIATYPE_Video;
    mt->subtype = MEDIASUBTYPE_RGB32;
    mt->bFixedSizeSamples = TRUE;
    mt->bTemporalCompression = FALSE;
    mt->lSampleSize = static_cast<ULONG>(width * height * 4);
    mt->formattype = FORMAT_VideoInfo;
    mt->cbFormat = sizeof(VIDEOINFOHEADER);
    mt->pbFormat = static_cast<BYTE*>(CoTaskMemAlloc(sizeof(VIDEOINFOHEADER)));
    if (!mt->pbFormat) return E_OUTOFMEMORY;

    auto* vih = reinterpret_cast<VIDEOINFOHEADER*>(mt->pbFormat);
    std::memset(vih, 0, sizeof(*vih));
    vih->rcSource = {0, 0, width, height};
    vih->rcTarget = {0, 0, width, height};
    vih->AvgTimePerFrame = 10000000LL / (fps > 0 ? fps : 30);
    vih->dwBitRate = static_cast<DWORD>(width * height * 4 * (fps > 0 ? fps : 30) * 8);
    vih->bmiHeader.biSize = sizeof(BITMAPINFOHEADER);
    vih->bmiHeader.biWidth = width;
    // Positive biHeight = standard bottom-up RGB32 (universal across Chrome/OBS/DirectShow).
    vih->bmiHeader.biHeight = height;
    vih->bmiHeader.biPlanes = 1;
    vih->bmiHeader.biBitCount = 32;
    vih->bmiHeader.biCompression = BI_RGB;
    vih->bmiHeader.biSizeImage = static_cast<DWORD>(width * height * 4);
    return S_OK;
}

class LeCamFilter;
class LeCamOutputPin;

// Enumerator for our single output pin
class LeCamEnumPins final : public IEnumPins {
public:
    LeCamEnumPins(IPin* pin, ULONG pos = 0) : ref_(1), pin_(pin), pos_(pos) {
        if (pin_) pin_->AddRef();
        g_dll_refs.fetch_add(1);
    }
    ~LeCamEnumPins() {
        if (pin_) pin_->Release();
        g_dll_refs.fetch_sub(1);
    }

    HRESULT STDMETHODCALLTYPE QueryInterface(REFIID riid, void** ppv) override {
        if (!ppv) return E_POINTER;
        if (riid == IID_IUnknown || riid == IID_IEnumPins) {
            *ppv = static_cast<IEnumPins*>(this);
            AddRef();
            return S_OK;
        }
        *ppv = nullptr;
        return E_NOINTERFACE;
    }
    ULONG STDMETHODCALLTYPE AddRef() override { return ref_.fetch_add(1) + 1; }
    ULONG STDMETHODCALLTYPE Release() override {
        ULONG r = ref_.fetch_sub(1) - 1;
        if (r == 0) delete this;
        return r;
    }

    HRESULT STDMETHODCALLTYPE Next(ULONG cPins, IPin** ppPins, ULONG* pcFetched) override {
        if (!ppPins) return E_POINTER;
        ULONG fetched = 0;
        if (pos_ == 0 && cPins > 0 && pin_) {
            ppPins[0] = pin_;
            pin_->AddRef();
            pos_ = 1;
            fetched = 1;
        }
        if (pcFetched) *pcFetched = fetched;
        return fetched == cPins ? S_OK : S_FALSE;
    }
    HRESULT STDMETHODCALLTYPE Skip(ULONG cPins) override {
        pos_ += cPins;
        return pos_ <= 1 ? S_OK : S_FALSE;
    }
    HRESULT STDMETHODCALLTYPE Reset() override {
        pos_ = 0;
        return S_OK;
    }
    HRESULT STDMETHODCALLTYPE Clone(IEnumPins** ppEnum) override {
        if (!ppEnum) return E_POINTER;
        *ppEnum = new LeCamEnumPins(pin_, pos_);
        return S_OK;
    }

private:
    std::atomic<ULONG> ref_;
    IPin* pin_;
    ULONG pos_;
};

// Enumerator for advertised RGB32 video modes
class LeCamEnumMediaTypes final : public IEnumMediaTypes {
public:
    explicit LeCamEnumMediaTypes(ULONG pos = 0) : ref_(1), pos_(pos) { g_dll_refs.fetch_add(1); }
    ~LeCamEnumMediaTypes() { g_dll_refs.fetch_sub(1); }

    HRESULT STDMETHODCALLTYPE QueryInterface(REFIID riid, void** ppv) override {
        if (!ppv) return E_POINTER;
        if (riid == IID_IUnknown || riid == IID_IEnumMediaTypes) {
            *ppv = static_cast<IEnumMediaTypes*>(this);
            AddRef();
            return S_OK;
        }
        *ppv = nullptr;
        return E_NOINTERFACE;
    }
    ULONG STDMETHODCALLTYPE AddRef() override { return ref_.fetch_add(1) + 1; }
    ULONG STDMETHODCALLTYPE Release() override {
        ULONG r = ref_.fetch_sub(1) - 1;
        if (r == 0) delete this;
        return r;
    }

    HRESULT STDMETHODCALLTYPE Next(ULONG cTypes, AM_MEDIA_TYPE** ppTypes, ULONG* pcFetched) override {
        if (!ppTypes) return E_POINTER;
        constexpr ULONG kCount = static_cast<ULONG>(sizeof(kPresets) / sizeof(kPresets[0]));
        ULONG fetched = 0;
        while (fetched < cTypes && pos_ < kCount) {
            auto* mt = static_cast<AM_MEDIA_TYPE*>(CoTaskMemAlloc(sizeof(AM_MEDIA_TYPE)));
            if (!mt) break;
            if (FAILED(InitRgb32MediaType(mt, kPresets[pos_].width, kPresets[pos_].height, kPresets[pos_].fps))) {
                CoTaskMemFree(mt);
                break;
            }
            ppTypes[fetched++] = mt;
            ++pos_;
        }
        if (pcFetched) *pcFetched = fetched;
        return fetched == cTypes ? S_OK : S_FALSE;
    }
    HRESULT STDMETHODCALLTYPE Skip(ULONG cTypes) override {
        constexpr ULONG kCount = static_cast<ULONG>(sizeof(kPresets) / sizeof(kPresets[0]));
        pos_ += cTypes;
        return pos_ <= kCount ? S_OK : S_FALSE;
    }
    HRESULT STDMETHODCALLTYPE Reset() override {
        pos_ = 0;
        return S_OK;
    }
    HRESULT STDMETHODCALLTYPE Clone(IEnumMediaTypes** ppEnum) override {
        if (!ppEnum) return E_POINTER;
        *ppEnum = new LeCamEnumMediaTypes(pos_);
        return S_OK;
    }

private:
    std::atomic<ULONG> ref_;
    ULONG pos_;
};

class LeCamOutputPin final : public IPin, public IAMStreamConfig, public IKsPropertySet {
public:
    explicit LeCamOutputPin(LeCamFilter* parent);
    ~LeCamOutputPin();

    // IUnknown
    HRESULT STDMETHODCALLTYPE QueryInterface(REFIID riid, void** ppv) override;
    ULONG STDMETHODCALLTYPE AddRef() override { return ref_.fetch_add(1) + 1; }
    ULONG STDMETHODCALLTYPE Release() override {
        ULONG r = ref_.fetch_sub(1) - 1;
        if (r == 0) delete this;
        return r;
    }

    // IPin
    HRESULT STDMETHODCALLTYPE Connect(IPin* pReceivePin, const AM_MEDIA_TYPE* pmt) override;
    HRESULT STDMETHODCALLTYPE ReceiveConnection(IPin*, const AM_MEDIA_TYPE*) override { return E_UNEXPECTED; }
    HRESULT STDMETHODCALLTYPE Disconnect() override;
    HRESULT STDMETHODCALLTYPE ConnectedTo(IPin** pPin) override;
    HRESULT STDMETHODCALLTYPE ConnectionMediaType(AM_MEDIA_TYPE* pmt) override;
    HRESULT STDMETHODCALLTYPE QueryPinInfo(PIN_INFO* pInfo) override;
    HRESULT STDMETHODCALLTYPE QueryDirection(PIN_DIRECTION* pPinDir) override {
        if (!pPinDir) return E_POINTER;
        *pPinDir = PINDIR_OUTPUT;
        return S_OK;
    }
    HRESULT STDMETHODCALLTYPE QueryId(LPWSTR* Id) override {
        if (!Id) return E_POINTER;
        constexpr wchar_t kId[] = L"Capture";
        *Id = static_cast<LPWSTR>(CoTaskMemAlloc(sizeof(kId)));
        if (!*Id) return E_OUTOFMEMORY;
        std::memcpy(*Id, kId, sizeof(kId));
        return S_OK;
    }
    HRESULT STDMETHODCALLTYPE QueryAccept(const AM_MEDIA_TYPE* pmt) override;
    HRESULT STDMETHODCALLTYPE EnumMediaTypes(IEnumMediaTypes** ppEnum) override {
        if (!ppEnum) return E_POINTER;
        *ppEnum = new LeCamEnumMediaTypes();
        return S_OK;
    }
    HRESULT STDMETHODCALLTYPE QueryInternalConnections(IPin**, ULONG*) override { return E_NOTIMPL; }
    HRESULT STDMETHODCALLTYPE EndOfStream() override { return S_OK; }
    HRESULT STDMETHODCALLTYPE BeginFlush() override { return S_OK; }
    HRESULT STDMETHODCALLTYPE EndFlush() override { return S_OK; }
    HRESULT STDMETHODCALLTYPE NewSegment(REFERENCE_TIME, REFERENCE_TIME, double) override { return S_OK; }

    // IAMStreamConfig
    HRESULT STDMETHODCALLTYPE SetFormat(AM_MEDIA_TYPE* pmt) override;
    HRESULT STDMETHODCALLTYPE GetFormat(AM_MEDIA_TYPE** ppmt) override;
    HRESULT STDMETHODCALLTYPE GetNumberOfCapabilities(int* piCount, int* piSize) override {
        if (!piCount || !piSize) return E_POINTER;
        *piCount = static_cast<int>(sizeof(kPresets) / sizeof(kPresets[0]));
        *piSize = sizeof(VIDEO_STREAM_CONFIG_CAPS);
        return S_OK;
    }
    HRESULT STDMETHODCALLTYPE GetStreamCaps(int iIndex, AM_MEDIA_TYPE** ppmt, BYTE* pSCC) override;

    // IKsPropertySet (identifies pin as PIN_CATEGORY_CAPTURE for Chrome/OBS/Zoom)
    HRESULT STDMETHODCALLTYPE Set(REFGUID, DWORD, LPVOID, DWORD, LPVOID, DWORD) override { return E_NOTIMPL; }
    HRESULT STDMETHODCALLTYPE Get(
        REFGUID guidPropSet, DWORD dwPropID, LPVOID, DWORD, LPVOID pPropData, DWORD cbPropData,
        DWORD* pcbReturned) override {
        if (guidPropSet != AMPROPSETID_Pin || dwPropID != AMPROPERTY_PIN_CATEGORY) return E_PROP_SET_UNSUPPORTED;
        if (pcbReturned) *pcbReturned = sizeof(GUID);
        if (!pPropData) return S_OK;
        if (cbPropData < sizeof(GUID)) return E_UNEXPECTED;
        *static_cast<GUID*>(pPropData) = PIN_CATEGORY_CAPTURE;
        return S_OK;
    }
    HRESULT STDMETHODCALLTYPE QuerySupported(REFGUID guidPropSet, DWORD dwPropID, DWORD* pTypeSupport) override {
        if (guidPropSet != AMPROPSETID_Pin || dwPropID != AMPROPERTY_PIN_CATEGORY) return E_PROP_SET_UNSUPPORTED;
        if (pTypeSupport) *pTypeSupport = KSPROPERTY_SUPPORT_GET;
        return S_OK;
    }

    void StartStreaming();
    void StopStreaming();

private:
    void PushLoop();
    void FillFrame(BYTE* dst, int dst_w, int dst_h, bool top_down);

    std::atomic<ULONG> ref_;
    LeCamFilter* parent_;
    std::mutex lock_;
    IPin* connected_ = nullptr;
    IMemInputPin* mem_input_ = nullptr;
    IMemAllocator* allocator_ = nullptr;
    AM_MEDIA_TYPE media_type_{};
    int width_ = 1280;
    int height_ = 720;
    int fps_ = 30;
    bool top_down_ = false;
    std::atomic<bool> running_{false};
    std::thread worker_;
};

class LeCamFilter final : public IBaseFilter {
public:
    LeCamFilter() : ref_(1) {
        g_dll_refs.fetch_add(1);
        pin_ = new LeCamOutputPin(this);
    }
    ~LeCamFilter() {
        if (pin_) {
            pin_->StopStreaming();
            pin_->Release();
        }
        if (clock_) clock_->Release();
        g_dll_refs.fetch_sub(1);
    }

    HRESULT STDMETHODCALLTYPE QueryInterface(REFIID riid, void** ppv) override {
        if (!ppv) return E_POINTER;
        if (riid == IID_IUnknown || riid == IID_IPersist || riid == IID_IMediaFilter || riid == IID_IBaseFilter) {
            *ppv = static_cast<IBaseFilter*>(this);
            AddRef();
            return S_OK;
        }
        *ppv = nullptr;
        return E_NOINTERFACE;
    }
    ULONG STDMETHODCALLTYPE AddRef() override { return ref_.fetch_add(1) + 1; }
    ULONG STDMETHODCALLTYPE Release() override {
        ULONG r = ref_.fetch_sub(1) - 1;
        if (r == 0) delete this;
        return r;
    }

    // IPersist
    HRESULT STDMETHODCALLTYPE GetClassID(CLSID* pClassID) override {
        if (!pClassID) return E_POINTER;
        *pClassID = CLSID_LeCamVirtualCam;
        return S_OK;
    }

    // IMediaFilter
    HRESULT STDMETHODCALLTYPE Stop() override {
        std::lock_guard<std::mutex> g(lock_);
        state_ = State_Stopped;
        if (pin_) pin_->StopStreaming();
        return S_OK;
    }
    HRESULT STDMETHODCALLTYPE Pause() override {
        std::lock_guard<std::mutex> g(lock_);
        state_ = State_Paused;
        return S_OK;
    }
    HRESULT STDMETHODCALLTYPE Run(REFERENCE_TIME) override {
        std::lock_guard<std::mutex> g(lock_);
        state_ = State_Running;
        if (pin_) pin_->StartStreaming();
        return S_OK;
    }
    HRESULT STDMETHODCALLTYPE GetState(DWORD, FILTER_STATE* State) override {
        if (!State) return E_POINTER;
        std::lock_guard<std::mutex> g(lock_);
        *State = state_;
        return S_OK;
    }
    HRESULT STDMETHODCALLTYPE SetSyncSource(IReferenceClock* pClock) override {
        std::lock_guard<std::mutex> g(lock_);
        if (clock_) clock_->Release();
        clock_ = pClock;
        if (clock_) clock_->AddRef();
        return S_OK;
    }
    HRESULT STDMETHODCALLTYPE GetSyncSource(IReferenceClock** pClock) override {
        if (!pClock) return E_POINTER;
        std::lock_guard<std::mutex> g(lock_);
        *pClock = clock_;
        if (clock_) clock_->AddRef();
        return S_OK;
    }

    // IBaseFilter
    HRESULT STDMETHODCALLTYPE EnumPins(IEnumPins** ppEnum) override {
        if (!ppEnum) return E_POINTER;
        *ppEnum = new LeCamEnumPins(pin_);
        return S_OK;
    }
    HRESULT STDMETHODCALLTYPE FindPin(LPCWSTR Id, IPin** ppPin) override {
        if (!ppPin) return E_POINTER;
        if (Id && std::wcscmp(Id, L"Capture") == 0 && pin_) {
            *ppPin = pin_;
            pin_->AddRef();
            return S_OK;
        }
        *ppPin = nullptr;
        return VFW_E_NOT_FOUND;
    }
    HRESULT STDMETHODCALLTYPE QueryFilterInfo(FILTER_INFO* pInfo) override {
        if (!pInfo) return E_POINTER;
        std::lock_guard<std::mutex> g(lock_);
        wcsncpy_s(pInfo->achName, kFriendlyName, _TRUNCATE);
        pInfo->pGraph = graph_;
        if (graph_) graph_->AddRef();
        return S_OK;
    }
    HRESULT STDMETHODCALLTYPE JoinFilterGraph(IFilterGraph* pGraph, LPCWSTR) override {
        std::lock_guard<std::mutex> g(lock_);
        graph_ = pGraph; // Weak reference per DirectShow contract
        return S_OK;
    }
    HRESULT STDMETHODCALLTYPE QueryVendorInfo(LPWSTR* pVendorInfo) override {
        if (!pVendorInfo) return E_POINTER;
        constexpr wchar_t kVendor[] = L"LeCam";
        *pVendorInfo = static_cast<LPWSTR>(CoTaskMemAlloc(sizeof(kVendor)));
        if (!*pVendorInfo) return E_OUTOFMEMORY;
        std::memcpy(*pVendorInfo, kVendor, sizeof(kVendor));
        return S_OK;
    }

private:
    std::atomic<ULONG> ref_;
    std::mutex lock_;
    FILTER_STATE state_ = State_Stopped;
    IFilterGraph* graph_ = nullptr;
    IReferenceClock* clock_ = nullptr;
    LeCamOutputPin* pin_ = nullptr;
};

LeCamOutputPin::LeCamOutputPin(LeCamFilter* parent) : ref_(1), parent_(parent) {
    g_dll_refs.fetch_add(1);
    InitRgb32MediaType(&media_type_, width_, height_, fps_);
}

LeCamOutputPin::~LeCamOutputPin() {
    StopStreaming();
    Disconnect();
    FreeMediaTypeFields(media_type_);
    g_dll_refs.fetch_sub(1);
}

HRESULT STDMETHODCALLTYPE LeCamOutputPin::QueryInterface(REFIID riid, void** ppv) {
    if (!ppv) return E_POINTER;
    if (riid == IID_IUnknown || riid == IID_IPin) {
        *ppv = static_cast<IPin*>(this);
        AddRef();
        return S_OK;
    }
    if (riid == IID_IAMStreamConfig) {
        *ppv = static_cast<IAMStreamConfig*>(this);
        AddRef();
        return S_OK;
    }
    if (riid == IID_IKsPropertySet) {
        *ppv = static_cast<IKsPropertySet*>(this);
        AddRef();
        return S_OK;
    }
    *ppv = nullptr;
    return E_NOINTERFACE;
}

HRESULT STDMETHODCALLTYPE LeCamOutputPin::QueryAccept(const AM_MEDIA_TYPE* pmt) {
    if (!pmt) return E_POINTER;
    if (pmt->majortype != MEDIATYPE_Video || pmt->subtype != MEDIASUBTYPE_RGB32) return S_FALSE;
    if (pmt->formattype != FORMAT_VideoInfo || pmt->cbFormat < sizeof(VIDEOINFOHEADER) || !pmt->pbFormat) {
        return S_FALSE;
    }
    const auto* vih = reinterpret_cast<const VIDEOINFOHEADER*>(pmt->pbFormat);
    int w = vih->bmiHeader.biWidth;
    int h = vih->bmiHeader.biHeight < 0 ? -vih->bmiHeader.biHeight : vih->bmiHeader.biHeight;
    if (w < 16 || h < 16 || w > 1920 || h > 1080) return S_FALSE;
    return S_OK;
}

HRESULT STDMETHODCALLTYPE LeCamOutputPin::SetFormat(AM_MEDIA_TYPE* pmt) {
    if (!pmt) return E_POINTER;
    if (QueryAccept(pmt) != S_OK) return VFW_E_TYPE_NOT_ACCEPTED;
    std::lock_guard<std::mutex> g(lock_);
    FreeMediaTypeFields(media_type_);
    HRESULT hr = CopyMediaTypeFields(&media_type_, pmt);
    if (FAILED(hr)) return hr;
    const auto* vih = reinterpret_cast<const VIDEOINFOHEADER*>(media_type_.pbFormat);
    width_ = vih->bmiHeader.biWidth;
    top_down_ = vih->bmiHeader.biHeight < 0;
    height_ = top_down_ ? -vih->bmiHeader.biHeight : vih->bmiHeader.biHeight;
    fps_ = vih->AvgTimePerFrame > 0 ? static_cast<int>(10000000LL / vih->AvgTimePerFrame) : 30;
    if (fps_ < 1 || fps_ > 60) fps_ = 30;
    return S_OK;
}

HRESULT STDMETHODCALLTYPE LeCamOutputPin::GetFormat(AM_MEDIA_TYPE** ppmt) {
    if (!ppmt) return E_POINTER;
    std::lock_guard<std::mutex> g(lock_);
    auto* mt = static_cast<AM_MEDIA_TYPE*>(CoTaskMemAlloc(sizeof(AM_MEDIA_TYPE)));
    if (!mt) return E_OUTOFMEMORY;
    HRESULT hr = CopyMediaTypeFields(mt, &media_type_);
    if (FAILED(hr)) {
        CoTaskMemFree(mt);
        return hr;
    }
    *ppmt = mt;
    return S_OK;
}

HRESULT STDMETHODCALLTYPE LeCamOutputPin::GetStreamCaps(int iIndex, AM_MEDIA_TYPE** ppmt, BYTE* pSCC) {
    constexpr int kCount = static_cast<int>(sizeof(kPresets) / sizeof(kPresets[0]));
    if (iIndex < 0 || iIndex >= kCount) return S_FALSE;
    if (!ppmt || !pSCC) return E_POINTER;

    const auto& p = kPresets[iIndex];
    auto* mt = static_cast<AM_MEDIA_TYPE*>(CoTaskMemAlloc(sizeof(AM_MEDIA_TYPE)));
    if (!mt) return E_OUTOFMEMORY;
    HRESULT hr = InitRgb32MediaType(mt, p.width, p.height, p.fps);
    if (FAILED(hr)) {
        CoTaskMemFree(mt);
        return hr;
    }
    *ppmt = mt;

    auto* scc = reinterpret_cast<VIDEO_STREAM_CONFIG_CAPS*>(pSCC);
    std::memset(scc, 0, sizeof(*scc));
    scc->guid = FORMAT_VideoInfo;
    scc->VideoStandard = AnalogVideo_None;
    scc->InputSize = {p.width, p.height};
    scc->MinCroppingSize = {p.width, p.height};
    scc->MaxCroppingSize = {p.width, p.height};
    scc->MinOutputSize = {p.width, p.height};
    scc->MaxOutputSize = {p.width, p.height};
    scc->MinFrameInterval = 10000000LL / 60;
    scc->MaxFrameInterval = 10000000LL / 15;
    return S_OK;
}

HRESULT STDMETHODCALLTYPE LeCamOutputPin::Connect(IPin* pReceivePin, const AM_MEDIA_TYPE* pmt) {
    if (!pReceivePin) return E_POINTER;
    std::lock_guard<std::mutex> g(lock_);
    if (connected_) return VFW_E_ALREADY_CONNECTED;

    AM_MEDIA_TYPE chosen{};
    if (pmt && QueryAccept(pmt) == S_OK) {
        CopyMediaTypeFields(&chosen, pmt);
    } else {
        CopyMediaTypeFields(&chosen, &media_type_);
    }

    HRESULT hr = pReceivePin->ReceiveConnection(this, &chosen);
    if (FAILED(hr)) {
        FreeMediaTypeFields(chosen);
        return hr;
    }

    IMemInputPin* mem_in = nullptr;
    hr = pReceivePin->QueryInterface(IID_IMemInputPin, reinterpret_cast<void**>(&mem_in));
    if (FAILED(hr) || !mem_in) {
        pReceivePin->Disconnect();
        FreeMediaTypeFields(chosen);
        return E_NOINTERFACE;
    }

    IMemAllocator* alloc = nullptr;
    hr = mem_in->GetAllocator(&alloc);
    if (FAILED(hr) || !alloc) {
        hr = CoCreateInstance(CLSID_MemoryAllocator, nullptr, CLSCTX_INPROC_SERVER, IID_IMemAllocator,
                              reinterpret_cast<void**>(&alloc));
    }
    if (FAILED(hr) || !alloc) {
        mem_in->Release();
        pReceivePin->Disconnect();
        FreeMediaTypeFields(chosen);
        return hr;
    }

    const auto* vih = reinterpret_cast<const VIDEOINFOHEADER*>(chosen.pbFormat);
    int w = vih->bmiHeader.biWidth;
    bool td = vih->bmiHeader.biHeight < 0;
    int h = td ? -vih->bmiHeader.biHeight : vih->bmiHeader.biHeight;

    ALLOCATOR_PROPERTIES req{}, actual{};
    req.cBuffers = 2;
    req.cbBuffer = w * h * 4;
    req.cbAlign = 1;
    alloc->SetProperties(&req, &actual);
    mem_in->NotifyAllocator(alloc, FALSE);

    FreeMediaTypeFields(media_type_);
    media_type_ = chosen;
    width_ = w;
    height_ = h;
    top_down_ = td;
    fps_ = vih->AvgTimePerFrame > 0 ? static_cast<int>(10000000LL / vih->AvgTimePerFrame) : 30;
    if (fps_ < 1 || fps_ > 60) fps_ = 30;

    connected_ = pReceivePin;
    connected_->AddRef();
    mem_input_ = mem_in;
    allocator_ = alloc;
    return S_OK;
}

HRESULT STDMETHODCALLTYPE LeCamOutputPin::Disconnect() {
    StopStreaming();
    std::lock_guard<std::mutex> g(lock_);
    if (allocator_) {
        allocator_->Decommit();
        allocator_->Release();
        allocator_ = nullptr;
    }
    if (mem_input_) {
        mem_input_->Release();
        mem_input_ = nullptr;
    }
    if (connected_) {
        connected_->Release();
        connected_ = nullptr;
    }
    return S_OK;
}

HRESULT STDMETHODCALLTYPE LeCamOutputPin::ConnectedTo(IPin** pPin) {
    if (!pPin) return E_POINTER;
    std::lock_guard<std::mutex> g(lock_);
    if (!connected_) {
        *pPin = nullptr;
        return VFW_E_NOT_CONNECTED;
    }
    *pPin = connected_;
    connected_->AddRef();
    return S_OK;
}

HRESULT STDMETHODCALLTYPE LeCamOutputPin::ConnectionMediaType(AM_MEDIA_TYPE* pmt) {
    if (!pmt) return E_POINTER;
    std::lock_guard<std::mutex> g(lock_);
    if (!connected_) return VFW_E_NOT_CONNECTED;
    return CopyMediaTypeFields(pmt, &media_type_);
}

HRESULT STDMETHODCALLTYPE LeCamOutputPin::QueryPinInfo(PIN_INFO* pInfo) {
    if (!pInfo) return E_POINTER;
    pInfo->pFilter = parent_;
    if (parent_) parent_->AddRef();
    pInfo->dir = PINDIR_OUTPUT;
    wcsncpy_s(pInfo->achName, L"Capture", _TRUNCATE);
    return S_OK;
}

void LeCamOutputPin::StartStreaming() {
    if (running_.exchange(true)) return;
    if (allocator_) allocator_->Commit();
    worker_ = std::thread(&LeCamOutputPin::PushLoop, this);
}

void LeCamOutputPin::StopStreaming() {
    if (!running_.exchange(false)) return;
    if (allocator_) allocator_->Decommit();
    if (worker_.joinable()) worker_.join();
}

void LeCamOutputPin::FillFrame(BYTE* dst, int dst_w, int dst_h, bool top_down) {
    HANDLE mapping = OpenFileMappingW(FILE_MAP_READ, FALSE, kShmName);
    if (mapping) {
        const auto* base = static_cast<const uint8_t*>(MapViewOfFile(mapping, FILE_MAP_READ, 0, 0, kShmTotalBytes));
        if (base) {
            const auto* hdr = reinterpret_cast<const LeCamShmHeader*>(base);
            if (hdr->magic == kShmMagic && hdr->version == kShmVersion &&
                hdr->is_live.load(std::memory_order_acquire) != 0) {
                uint32_t slot = hdr->active_slot.load(std::memory_order_acquire) & 1u;
                int src_w = static_cast<int>(hdr->width.load(std::memory_order_relaxed));
                int src_h = static_cast<int>(hdr->height.load(std::memory_order_relaxed));
                if (src_w >= 16 && src_h >= 16 && static_cast<size_t>(src_w) * src_h * 4 <= kShmSlotBytes) {
                    const uint8_t* src = base + kShmHeaderBytes + static_cast<size_t>(slot) * kShmSlotBytes;
                    // Nearest-neighbor copy with optional vertical flip for bottom-up RGB32
                    for (int y = 0; y < dst_h; ++y) {
                        int sy = (y * src_h) / dst_h;
                        int out_y = top_down ? y : (dst_h - 1 - y);
                        BYTE* row_dst = dst + static_cast<size_t>(out_y) * dst_w * 4;
                        const uint8_t* row_src = src + static_cast<size_t>(sy) * src_w * 4;
                        if (src_w == dst_w) {
                            std::memcpy(row_dst, row_src, static_cast<size_t>(dst_w) * 4);
                        } else {
                            for (int x = 0; x < dst_w; ++x) {
                                int sx = (x * src_w) / dst_w;
                                std::memcpy(row_dst + x * 4, row_src + sx * 4, 4);
                            }
                        }
                    }
                    UnmapViewOfFile(base);
                    CloseHandle(mapping);
                    return;
                }
            }
            UnmapViewOfFile(base);
        }
        CloseHandle(mapping);
    }

    // Standby dark-gold LeCam gradient when LeCam is closed or virtual cam is stopped
    for (int y = 0; y < dst_h; ++y) {
        int out_y = top_down ? y : (dst_h - 1 - y);
        BYTE* row = dst + static_cast<size_t>(out_y) * dst_w * 4;
        uint8_t base_luma = static_cast<uint8_t>(18 + (y * 16) / dst_h);
        for (int x = 0; x < dst_w; ++x) {
            row[x * 4 + 0] = base_luma;
            row[x * 4 + 1] = static_cast<uint8_t>(base_luma + 4);
            row[x * 4 + 2] = static_cast<uint8_t>(base_luma + 10);
            row[x * 4 + 3] = 255;
        }
    }
}

void LeCamOutputPin::PushLoop() {
    const REFERENCE_TIME frame_dur = 10000000LL / (fps_ > 0 ? fps_ : 30);
    const DWORD sleep_ms = static_cast<DWORD>(1000 / (fps_ > 0 ? fps_ : 30));
    REFERENCE_TIME pts = 0;

    while (running_.load(std::memory_order_acquire)) {
        IMemAllocator* alloc = nullptr;
        IMemInputPin* sink = nullptr;
        int w = 1280, h = 720;
        bool td = false;
        {
            std::lock_guard<std::mutex> g(lock_);
            alloc = allocator_;
            sink = mem_input_;
            w = width_;
            h = height_;
            td = top_down_;
            if (alloc) alloc->AddRef();
            if (sink) sink->AddRef();
        }
        if (!alloc || !sink) {
            if (alloc) alloc->Release();
            if (sink) sink->Release();
            Sleep(50);
            continue;
        }

        IMediaSample* sample = nullptr;
        if (SUCCEEDED(alloc->GetBuffer(&sample, nullptr, nullptr, 0)) && sample) {
            BYTE* ptr = nullptr;
            if (SUCCEEDED(sample->GetPointer(&ptr)) && ptr && sample->GetSize() >= w * h * 4) {
                FillFrame(ptr, w, h, td);
                sample->SetActualDataLength(w * h * 4);
                REFERENCE_TIME end = pts + frame_dur;
                sample->SetTime(&pts, &end);
                sample->SetSyncPoint(TRUE);
                sink->Receive(sample);
                pts = end;
            }
            sample->Release();
        }
        alloc->Release();
        sink->Release();
        Sleep(sleep_ms);
    }
}

class LeCamClassFactory final : public IClassFactory {
public:
    LeCamClassFactory() : ref_(1) { g_dll_refs.fetch_add(1); }
    ~LeCamClassFactory() { g_dll_refs.fetch_sub(1); }

    HRESULT STDMETHODCALLTYPE QueryInterface(REFIID riid, void** ppv) override {
        if (!ppv) return E_POINTER;
        if (riid == IID_IUnknown || riid == IID_IClassFactory) {
            *ppv = static_cast<IClassFactory*>(this);
            AddRef();
            return S_OK;
        }
        *ppv = nullptr;
        return E_NOINTERFACE;
    }
    ULONG STDMETHODCALLTYPE AddRef() override { return ref_.fetch_add(1) + 1; }
    ULONG STDMETHODCALLTYPE Release() override {
        ULONG r = ref_.fetch_sub(1) - 1;
        if (r == 0) delete this;
        return r;
    }
    HRESULT STDMETHODCALLTYPE CreateInstance(IUnknown* pUnkOuter, REFIID riid, void** ppv) override {
        if (pUnkOuter) return CLASS_E_NOAGGREGATION;
        auto* filter = new LeCamFilter();
        HRESULT hr = filter->QueryInterface(riid, ppv);
        filter->Release();
        return hr;
    }
    HRESULT STDMETHODCALLTYPE LockServer(BOOL fLock) override {
        if (fLock) g_dll_refs.fetch_add(1);
        else g_dll_refs.fetch_sub(1);
        return S_OK;
    }

private:
    std::atomic<ULONG> ref_;
};

static HRESULT SetRegString(HKEY root, const wchar_t* subkey, const wchar_t* name, const wchar_t* value) {
    HKEY key = nullptr;
    LONG rc = RegCreateKeyExW(root, subkey, 0, nullptr, 0, KEY_WRITE, nullptr, &key, nullptr);
    if (rc != ERROR_SUCCESS) return HRESULT_FROM_WIN32(rc);
    rc = RegSetValueExW(key, name, 0, REG_SZ, reinterpret_cast<const BYTE*>(value),
                        static_cast<DWORD>((std::wcslen(value) + 1) * sizeof(wchar_t)));
    RegCloseKey(key);
    return HRESULT_FROM_WIN32(rc);
}

BOOL WINAPI DllMain(HINSTANCE hinst, DWORD reason, LPVOID) {
    if (reason == DLL_PROCESS_ATTACH) {
        g_module = hinst;
        DisableThreadLibraryCalls(hinst);
    }
    return TRUE;
}

STDAPI DllCanUnloadNow() {
    return g_dll_refs.load() == 0 ? S_OK : S_FALSE;
}

STDAPI DllGetClassObject(REFCLSID rclsid, REFIID riid, LPVOID* ppv) {
    if (rclsid != CLSID_LeCamVirtualCam) return CLASS_E_CLASSNOTAVAILABLE;
    auto* factory = new LeCamClassFactory();
    HRESULT hr = factory->QueryInterface(riid, ppv);
    factory->Release();
    return hr;
}

STDAPI DllRegisterServer() {
    wchar_t dll_path[MAX_PATH]{};
    if (GetModuleFileNameW(g_module, dll_path, MAX_PATH) == 0) {
        return HRESULT_FROM_WIN32(GetLastError());
    }

    std::wstring clsid_key = std::wstring(L"CLSID\\") + kClsidStr;
    std::wstring inproc_key = clsid_key + L"\\InprocServer32";
    HRESULT hr = SetRegString(HKEY_CLASSES_ROOT, clsid_key.c_str(), nullptr, kFriendlyName);
    if (FAILED(hr)) return hr;
    hr = SetRegString(HKEY_CLASSES_ROOT, inproc_key.c_str(), nullptr, dll_path);
    if (FAILED(hr)) return hr;
    hr = SetRegString(HKEY_CLASSES_ROOT, inproc_key.c_str(), L"ThreadingModel", L"Both");
    if (FAILED(hr)) return hr;

    CoInitializeEx(nullptr, COINIT_MULTITHREADED);
    IFilterMapper2* mapper = nullptr;
    hr = CoCreateInstance(CLSID_FilterMapper2, nullptr, CLSCTX_INPROC_SERVER, IID_IFilterMapper2,
                          reinterpret_cast<void**>(&mapper));
    if (SUCCEEDED(hr) && mapper) {
        REGPINTYPES pin_type{&MEDIATYPE_Video, &MEDIASUBTYPE_RGB32};
        REGFILTERPINS2 pin{};
        pin.dwFlags = REG_PINFLAG_B_OUTPUT;
        pin.cInstances = 1;
        pin.nMediaTypes = 1;
        pin.lpMediaType = &pin_type;
        pin.clsPinCategory = &PIN_CATEGORY_CAPTURE;

        REGFILTER2 rf2{};
        rf2.dwVersion = 2;
        rf2.dwMerit = MERIT_DO_NOT_USE;
        rf2.cPins2 = 1;
        rf2.rgPins2 = &pin;

        hr = mapper->RegisterFilter(CLSID_LeCamVirtualCam, kFriendlyName, nullptr, &CLSID_VideoInputDeviceCategory,
                                    kFriendlyName, &rf2);
        mapper->Release();
    }
    return hr;
}

STDAPI DllUnregisterServer() {
    CoInitializeEx(nullptr, COINIT_MULTITHREADED);
    IFilterMapper2* mapper = nullptr;
    if (SUCCEEDED(CoCreateInstance(CLSID_FilterMapper2, nullptr, CLSCTX_INPROC_SERVER, IID_IFilterMapper2,
                                   reinterpret_cast<void**>(&mapper))) &&
        mapper) {
        mapper->UnregisterFilter(&CLSID_VideoInputDeviceCategory, kFriendlyName, CLSID_LeCamVirtualCam);
        mapper->Release();
    }
    std::wstring clsid_key = std::wstring(L"CLSID\\") + kClsidStr;
    RegDeleteTreeW(HKEY_CLASSES_ROOT, clsid_key.c_str());
    return S_OK;
}
