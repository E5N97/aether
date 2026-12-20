/* Direct NVENC for Aether: the driver's nvEncodeAPI64.dll, loaded at run time, encoding NV12
 * D3D11 textures with no frame hold-back (P1 preset, ultra-low-latency tuning, CBR with a
 * one-frame VBV, no B-frames, infinite GOP, IDR on request). Media Foundation's NVIDIA encoder
 * emits a frame only when the next one arrives; this emits each frame as soon as it is encoded.
 *
 * Submit and collect may run on different threads, like AMF's: one lock guards registration,
 * mapping and EncodePicture; LockBitstream (which waits for the GPU) runs outside it. */

#define WIN32_LEAN_AND_MEAN
#include <windows.h>
#include <d3d11.h>
#include <stdio.h>
#include <string.h>
#include <stdlib.h>
#include "nvEncodeAPI.h"

#define RING 4
#define MAX_REGS 16

typedef NVENCSTATUS(NVENCAPI *CreateInstanceFn)(NV_ENCODE_API_FUNCTION_LIST *);
typedef NVENCSTATUS(NVENCAPI *MaxVersionFn)(uint32_t *);

typedef struct {
    NV_ENCODE_API_FUNCTION_LIST f;
    void *enc;
    NV_ENC_OUTPUT_PTR bs[RING];
    NV_ENC_INPUT_PTR mapped[RING];
    void *reg_tex[MAX_REGS];
    NV_ENC_REGISTERED_PTR reg[MAX_REGS];
    int nregs;
    /* submitted: written by the capture thread (aether_nvenc_submit, under lock, atomically) and read
     * by the collector without the lock. collected: written by the collector under lock. */
    unsigned submitted, collected;
    uint32_t width, height;
    /* Kept for nvEncReconfigureEncoder (live bitrate changes); ip.encodeConfig points at cfg. */
    NV_ENC_CONFIG cfg;
    NV_ENC_INITIALIZE_PARAMS ip;
    uint64_t frame;
    CRITICAL_SECTION lock;
} Nv;

static HMODULE g_dll;

/* Errors from submit (capture thread) and lock (collector thread) go to the calling thread's own
 * buffer, so one thread can't overwrite a message the other is about to read. */
static __declspec(thread) char t_err[512];

static int fail(Nv *nv, char *err, size_t errlen, const char *what, NVENCSTATUS st) {
    const char *detail = (nv && nv->enc && nv->f.nvEncGetLastErrorString) ? nv->f.nvEncGetLastErrorString(nv->enc) : "";
    char *dst = err ? err : t_err;
    size_t len = err ? errlen : sizeof t_err;
    if (dst && len) snprintf(dst, len, "%s (NVENC status %d%s%s)", what, (int)st, detail && *detail ? ": " : "", detail ? detail : "");
    return (int)st ? (int)st : -1;
}

const char *aether_nvenc_error(Nv *nv) { (void)nv; return t_err; }

void aether_nvenc_close(Nv *nv) {
    if (!nv) return;
    if (nv->enc) {
        for (unsigned s = nv->collected; s != nv->submitted; s++) {
            if (nv->mapped[s % RING]) nv->f.nvEncUnmapInputResource(nv->enc, nv->mapped[s % RING]);
        }
        for (int i = 0; i < RING; i++)
            if (nv->bs[i]) nv->f.nvEncDestroyBitstreamBuffer(nv->enc, nv->bs[i]);
        for (int i = 0; i < nv->nregs; i++) nv->f.nvEncUnregisterResource(nv->enc, nv->reg[i]);
        nv->f.nvEncDestroyEncoder(nv->enc);
    }
    DeleteCriticalSection(&nv->lock);
    free(nv);
}

/* codec: 0 = H.264, 1 = HEVC. Returns NULL with `err` filled on failure. */
Nv *aether_nvenc_open(ID3D11Device *device, int codec, uint32_t width, uint32_t height, uint32_t fps, uint32_t bitrate, char *err, size_t errlen) {
    if (!g_dll) g_dll = LoadLibraryW(L"nvEncodeAPI64.dll");
    if (!g_dll) {
        snprintf(err, errlen, "NVIDIA's encoder (nvEncodeAPI64.dll) is not installed");
        return NULL;
    }
    MaxVersionFn maxver = (MaxVersionFn)GetProcAddress(g_dll, "NvEncodeAPIGetMaxSupportedVersion");
    CreateInstanceFn create = (CreateInstanceFn)GetProcAddress(g_dll, "NvEncodeAPICreateInstance");
    if (!maxver || !create) {
        snprintf(err, errlen, "nvEncodeAPI64.dll is missing its entry points");
        return NULL;
    }
    uint32_t have = 0, want = (NVENCAPI_MAJOR_VERSION << 4) | NVENCAPI_MINOR_VERSION;
    if (maxver(&have) != NV_ENC_SUCCESS || have < want) {
        snprintf(err, errlen, "the NVIDIA driver is too old for NVENC API %d.%d (it has %u.%u): update the driver", NVENCAPI_MAJOR_VERSION, NVENCAPI_MINOR_VERSION, have >> 4, have & 15);
        return NULL;
    }

    Nv *nv = (Nv *)calloc(1, sizeof(Nv));
    if (!nv) return NULL;
    InitializeCriticalSection(&nv->lock);
    nv->width = width;
    nv->height = height;
    nv->f.version = NV_ENCODE_API_FUNCTION_LIST_VER;
    NVENCSTATUS st = create(&nv->f);
    if (st != NV_ENC_SUCCESS) { fail(nv, err, errlen, "load NVENC", st); aether_nvenc_close(nv); return NULL; }

    NV_ENC_OPEN_ENCODE_SESSION_EX_PARAMS op = {0};
    op.version = NV_ENC_OPEN_ENCODE_SESSION_EX_PARAMS_VER;
    op.deviceType = NV_ENC_DEVICE_TYPE_DIRECTX;
    op.device = device;
    op.apiVersion = NVENCAPI_VERSION;
    st = nv->f.nvEncOpenEncodeSessionEx(&op, &nv->enc);
    if (st != NV_ENC_SUCCESS) { nv->enc = NULL; fail(nv, err, errlen, "open an NVENC session on this GPU", st); aether_nvenc_close(nv); return NULL; }

    GUID codec_guid = codec ? NV_ENC_CODEC_HEVC_GUID : NV_ENC_CODEC_H264_GUID;
    NV_ENC_PRESET_CONFIG pc = {0};
    pc.version = NV_ENC_PRESET_CONFIG_VER;
    pc.presetCfg.version = NV_ENC_CONFIG_VER;
    st = nv->f.nvEncGetEncodePresetConfigEx(nv->enc, codec_guid, NV_ENC_PRESET_P1_GUID, NV_ENC_TUNING_INFO_ULTRA_LOW_LATENCY, &pc);
    if (st != NV_ENC_SUCCESS) { fail(nv, err, errlen, "read the low-latency preset", st); aether_nvenc_close(nv); return NULL; }

    nv->cfg = pc.presetCfg;
    nv->cfg.version = NV_ENC_CONFIG_VER;
    nv->cfg.gopLength = NVENC_INFINITE_GOPLENGTH;
    nv->cfg.frameIntervalP = 1;
    nv->cfg.rcParams.rateControlMode = NV_ENC_PARAMS_RC_CBR;
    nv->cfg.rcParams.averageBitRate = bitrate;
    nv->cfg.rcParams.maxBitRate = bitrate;
    nv->cfg.rcParams.vbvBufferSize = bitrate / (fps ? fps : 60); /* one frame */
    nv->cfg.rcParams.vbvInitialDelay = nv->cfg.rcParams.vbvBufferSize;
    nv->cfg.rcParams.zeroReorderDelay = 1;
    nv->cfg.rcParams.enableLookahead = 0;
    nv->cfg.rcParams.enableAQ = 0;
    if (codec) {
        nv->cfg.encodeCodecConfig.hevcConfig.idrPeriod = NVENC_INFINITE_GOPLENGTH;
        nv->cfg.encodeCodecConfig.hevcConfig.repeatSPSPPS = 1;
        nv->cfg.encodeCodecConfig.hevcConfig.chromaFormatIDC = 1;
    } else {
        nv->cfg.encodeCodecConfig.h264Config.idrPeriod = NVENC_INFINITE_GOPLENGTH;
        nv->cfg.encodeCodecConfig.h264Config.repeatSPSPPS = 1;
        nv->cfg.encodeCodecConfig.h264Config.chromaFormatIDC = 1;
    }

    memset(&nv->ip, 0, sizeof nv->ip);
    nv->ip.version = NV_ENC_INITIALIZE_PARAMS_VER;
    nv->ip.encodeGUID = codec_guid;
    nv->ip.presetGUID = NV_ENC_PRESET_P1_GUID;
    nv->ip.tuningInfo = NV_ENC_TUNING_INFO_ULTRA_LOW_LATENCY;
    nv->ip.encodeWidth = nv->ip.darWidth = nv->ip.maxEncodeWidth = width;
    nv->ip.encodeHeight = nv->ip.darHeight = nv->ip.maxEncodeHeight = height;
    nv->ip.frameRateNum = fps ? fps : 60;
    nv->ip.frameRateDen = 1;
    nv->ip.enablePTD = 1;
    nv->ip.encodeConfig = &nv->cfg;
    st = nv->f.nvEncInitializeEncoder(nv->enc, &nv->ip);
    if (st != NV_ENC_SUCCESS) { fail(nv, err, errlen, "start the encoder", st); aether_nvenc_close(nv); return NULL; }

    for (int i = 0; i < RING; i++) {
        NV_ENC_CREATE_BITSTREAM_BUFFER b = {0};
        b.version = NV_ENC_CREATE_BITSTREAM_BUFFER_VER;
        st = nv->f.nvEncCreateBitstreamBuffer(nv->enc, &b);
        if (st != NV_ENC_SUCCESS) { fail(nv, err, errlen, "create output buffers", st); aether_nvenc_close(nv); return NULL; }
        nv->bs[i] = b.bitstreamBuffer;
    }
    return nv;
}

static NV_ENC_REGISTERED_PTR registered(Nv *nv, ID3D11Texture2D *tex) {
    for (int i = 0; i < nv->nregs; i++)
        if (nv->reg_tex[i] == tex) return nv->reg[i];
    if (nv->nregs == MAX_REGS) { snprintf(t_err, sizeof t_err, "too many input textures to register (%d)", MAX_REGS); return NULL; }
    NV_ENC_REGISTER_RESOURCE r = {0};
    r.version = NV_ENC_REGISTER_RESOURCE_VER;
    r.resourceType = NV_ENC_INPUT_RESOURCE_TYPE_DIRECTX;
    r.width = nv->width;
    r.height = nv->height;
    r.resourceToRegister = tex;
    r.bufferFormat = NV_ENC_BUFFER_FORMAT_NV12;
    r.bufferUsage = NV_ENC_INPUT_IMAGE;
    NVENCSTATUS st = nv->f.nvEncRegisterResource(nv->enc, &r);
    if (st != NV_ENC_SUCCESS) { fail(nv, NULL, 0, "register the input texture", st); return NULL; }
    nv->reg_tex[nv->nregs] = tex;
    nv->reg[nv->nregs++] = r.registeredResource;
    return r.registeredResource;
}

/* Queue one frame. 0 on success. Pair every successful submit with one collect, in order. */
int aether_nvenc_submit(Nv *nv, ID3D11Texture2D *tex, int force_idr) {
    int rc = 0;
    EnterCriticalSection(&nv->lock);
    if (nv->submitted - nv->collected >= RING) {
        snprintf(t_err, sizeof t_err, "too many frames in flight");
        rc = -1;
        goto out;
    }
    NV_ENC_REGISTERED_PTR reg = registered(nv, tex);
    if (!reg) { rc = -1; goto out; }
    NV_ENC_MAP_INPUT_RESOURCE m = {0};
    m.version = NV_ENC_MAP_INPUT_RESOURCE_VER;
    m.registeredResource = reg;
    NVENCSTATUS st = nv->f.nvEncMapInputResource(nv->enc, &m);
    if (st != NV_ENC_SUCCESS) { rc = fail(nv, NULL, 0, "map the input texture", st); goto out; }
    unsigned slot = nv->submitted % RING;
    nv->mapped[slot] = m.mappedResource;

    NV_ENC_PIC_PARAMS p = {0};
    p.version = NV_ENC_PIC_PARAMS_VER;
    p.inputWidth = nv->width;
    p.inputHeight = nv->height;
    p.inputBuffer = m.mappedResource;
    p.outputBitstream = nv->bs[slot];
    p.bufferFmt = m.mappedBufferFmt;
    p.pictureStruct = NV_ENC_PIC_STRUCT_FRAME;
    p.inputTimeStamp = nv->frame++;
    if (force_idr) p.encodePicFlags = NV_ENC_PIC_FLAG_FORCEIDR | NV_ENC_PIC_FLAG_OUTPUT_SPSPPS;
    st = nv->f.nvEncEncodePicture(nv->enc, &p);
    if (st != NV_ENC_SUCCESS) {
        nv->f.nvEncUnmapInputResource(nv->enc, m.mappedResource);
        nv->mapped[slot] = NULL;
        rc = fail(nv, NULL, 0, "encode", st);
        goto out;
    }
    InterlockedIncrement((volatile LONG *)&nv->submitted);
out:
    LeaveCriticalSection(&nv->lock);
    return rc;
}

/* Wait for the oldest submitted frame and lock its bitstream: *data/*len stay valid until
 * aether_nvenc_unlock. *keyframe is 1 for an IDR/I frame. 0 on success. */
int aether_nvenc_lock(Nv *nv, const uint8_t **data, uint32_t *len, int *keyframe) {
    /* No lock here: the capture thread may be submitting the next frame meanwhile, so submitted is
     * read atomically (it is incremented atomically). Either value it can see counts the frame this
     * collector was handed, which aether_nvenc_submit had already counted before returning. collected
     * is written only by this thread. */
    unsigned collected = nv->collected;
    unsigned submitted = (unsigned)ReadAcquire((const volatile LONG *)&nv->submitted);
    if (collected == submitted) {
        snprintf(t_err, sizeof t_err, "nothing submitted");
        return -1;
    }
    NV_ENC_LOCK_BITSTREAM l = {0};
    l.version = NV_ENC_LOCK_BITSTREAM_VER;
    l.outputBitstream = nv->bs[collected % RING];
    NVENCSTATUS st = nv->f.nvEncLockBitstream(nv->enc, &l);
    if (st != NV_ENC_SUCCESS) {
        /* Drop this frame but keep submit and collect in step: otherwise every later collect would
         * return the frame before it, and the ring would fill up. The caller forces an IDR. */
        int rc = fail(nv, NULL, 0, "read the encoded frame", st);
        unsigned slot = collected % RING;
        EnterCriticalSection(&nv->lock);
        if (nv->mapped[slot]) nv->f.nvEncUnmapInputResource(nv->enc, nv->mapped[slot]);
        nv->mapped[slot] = NULL;
        nv->collected++;
        LeaveCriticalSection(&nv->lock);
        return rc;
    }
    *data = (const uint8_t *)l.bitstreamBufferPtr;
    *len = l.bitstreamSizeInBytes;
    *keyframe = l.pictureType == NV_ENC_PIC_TYPE_IDR || l.pictureType == NV_ENC_PIC_TYPE_I;
    return 0;
}

void aether_nvenc_unlock(Nv *nv) {
    unsigned slot = nv->collected % RING;
    nv->f.nvEncUnlockBitstream(nv->enc, nv->bs[slot]);
    EnterCriticalSection(&nv->lock);
    if (nv->mapped[slot]) nv->f.nvEncUnmapInputResource(nv->enc, nv->mapped[slot]);
    nv->mapped[slot] = NULL;
    nv->collected++;
    LeaveCriticalSection(&nv->lock);
}

/* Change the target bitrate mid-session, without a new IDR: CBR average = max = bitrate, VBV one
 * frame. Called from the submit thread between frames. 0 on success. */
int aether_nvenc_set_bitrate(Nv *nv, uint32_t bitrate) {
    EnterCriticalSection(&nv->lock);
    uint32_t fps = nv->ip.frameRateNum ? nv->ip.frameRateNum : 60;
    NV_ENC_RC_PARAMS old = nv->cfg.rcParams;
    nv->cfg.rcParams.averageBitRate = bitrate;
    nv->cfg.rcParams.maxBitRate = bitrate;
    nv->cfg.rcParams.vbvBufferSize = bitrate / fps;
    nv->cfg.rcParams.vbvInitialDelay = nv->cfg.rcParams.vbvBufferSize;
    NV_ENC_RECONFIGURE_PARAMS rp = {0};
    rp.version = NV_ENC_RECONFIGURE_PARAMS_VER;
    rp.reInitEncodeParams = nv->ip;
    rp.reInitEncodeParams.encodeConfig = &nv->cfg;
    NVENCSTATUS st = nv->f.nvEncReconfigureEncoder(nv->enc, &rp);
    if (st != NV_ENC_SUCCESS) {
        /* Some drivers refuse a new VBV size without a reset: keep the old one, change the rate. */
        nv->cfg.rcParams.vbvBufferSize = old.vbvBufferSize;
        nv->cfg.rcParams.vbvInitialDelay = old.vbvInitialDelay;
        st = nv->f.nvEncReconfigureEncoder(nv->enc, &rp);
    }
    int rc = 0;
    if (st != NV_ENC_SUCCESS) {
        nv->cfg.rcParams = old;
        rc = fail(nv, NULL, 0, "change the bitrate", st);
    }
    LeaveCriticalSection(&nv->lock);
    return rc;
}
