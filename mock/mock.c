/* Faux pilote AMF pour les tests : construit avec les en-têtes officiels d'AMD.
   Il refuse tout nom de réglage inconnu et renvoie un vrai flux vidéo image par image. */
#include <stdio.h>
#include <stdlib.h>
#include <wchar.h>
#include "core/Factory.h"
#include "components/VideoEncoderAV1.h"
#include "known.h"
#define N 150
static int live = 0, props = 0, unknown = 0, inited = 0, drained = 0, queued = 0, out = 0, w0, h0;
static unsigned char* stream; static int off[N + 1];
__declspec(dllexport) int mock_live(void) { return live; }
__declspec(dllexport) int mock_unknown(void) { return unknown; }
__declspec(dllexport) int mock_props(void) { return props; }
typedef struct { const void* v; int rc; void* data; size_t n; } Obj;
static Obj* mk(const void* v) { Obj* o = calloc(1, sizeof *o); o->v = v; o->rc = 1; live++; return o; }
static amf_long rel(void* p) { Obj* o = p; int r = --o->rc; if (r < 0) abort(); if (!r) { live--; free(o); } return r; }
static amf_long AMF_STD_CALL bRel(AMFBuffer* p) { return rel(p); }
static amf_size AMF_STD_CALL bSize(AMFBuffer* p) { return ((Obj*)p)->n; }
static void* AMF_STD_CALL bNat(AMFBuffer* p) { return ((Obj*)p)->data; }
static AMF_RESULT AMF_STD_CALL bQI(AMFBuffer* p, const AMFGuid* g, void** r) {
  AMFGuid want = IID_AMFBuffer(); if (memcmp(&want, g, sizeof want)) return AMF_NO_INTERFACE;
  ((Obj*)p)->rc++; *r = p; return AMF_OK; }
static AMFBufferVtbl BV = { .Release = bRel, .GetSize = bSize, .GetNative = bNat, .QueryInterface = bQI };
static amf_long AMF_STD_CALL sRel(AMFSurface* p) { return rel(p); }
static void AMF_STD_CALL sPts(AMFSurface* p, amf_pts t) { (void)p; if (t != (amf_pts)queued * 10000000 / 60) abort(); }
static AMF_RESULT AMF_STD_CALL sSet(AMFSurface* p, const wchar_t* n, AMFVariantStruct v) {
  (void)p; for (int i = 0; KNOWN[i]; i++) if (!wcscmp(KNOWN[i], n)) return v.type == AMF_VARIANT_INT64 ? AMF_OK : AMF_INVALID_DATA_TYPE;
  unknown++; wprintf(L"inconnu: %ls\n", n); return AMF_NOT_FOUND; }
static AMFSurfaceVtbl SV = { .Release = sRel, .SetPts = sPts, .SetProperty = sSet };
static AMF_RESULT AMF_STD_CALL cSet(AMFComponent* c, const wchar_t* n, AMFVariantStruct v) {
  (void)c; props++;
  for (int i = 0; KNOWN[i]; i++) if (!wcscmp(KNOWN[i], n)) {
    if (wcsstr(n, L"FrameSize")) { if (v.type != AMF_VARIANT_SIZE) return AMF_INVALID_DATA_TYPE; w0 = v.sizeValue.width; h0 = v.sizeValue.height; }
    else if (wcsstr(n, L"FrameRate")) { if (v.type != AMF_VARIANT_RATE || v.rateValue.num != 60 || v.rateValue.den != 1) return AMF_INVALID_DATA_TYPE; }
    else if (wcsstr(n, L"PreAnalysis")) { if (v.type != AMF_VARIANT_BOOL) return AMF_INVALID_DATA_TYPE; }
    else if (v.type != AMF_VARIANT_INT64) return AMF_INVALID_DATA_TYPE;
    return AMF_OK; }
  unknown++; wprintf(L"inconnu: %ls\n", n); return AMF_NOT_FOUND; }
static AMF_RESULT AMF_STD_CALL cGet(AMFComponent* c, const wchar_t* n, AMFVariantStruct* v) {
  (void)c; if (!wcsstr(n, L"ExtraData")) return AMF_NOT_FOUND;
  Obj* b = mk(&BV); b->data = stream; b->n = off[1]; v->type = AMF_VARIANT_INTERFACE; v->pInterface = (AMFInterface*)b; return AMF_OK; }
static AMF_RESULT AMF_STD_CALL cInit(AMFComponent* c, AMF_SURFACE_FORMAT f, amf_int32 w, amf_int32 h) {
  (void)c; if (f != AMF_SURFACE_NV12 || w != w0 || h != h0) return AMF_INVALID_ARG; inited = 1; return AMF_OK; }
static AMF_RESULT AMF_STD_CALL cSub(AMFComponent* c, AMFData* d) { (void)c; (void)d; if (!inited) return AMF_NOT_INITIALIZED; if (queued - out >= 8) return AMF_INPUT_FULL; queued++; return AMF_OK; }
static AMF_RESULT AMF_STD_CALL cOut(AMFComponent* c, AMFData** d) { (void)c;
  if (out >= queued) return drained ? AMF_EOF : AMF_REPEAT;
  Obj* b = mk(&BV); b->data = stream + off[out]; b->n = off[out + 1] - off[out]; out++; *d = (AMFData*)b; return AMF_OK; }
static AMF_RESULT AMF_STD_CALL cDrain(AMFComponent* c) { (void)c; drained = 1; return AMF_OK; }
static AMF_RESULT AMF_STD_CALL cTerm(AMFComponent* c) { (void)c; return AMF_OK; }
static amf_long AMF_STD_CALL cRel(AMFComponent* c) { return rel(c); }
static AMFComponentVtbl CV = { .Release = cRel, .SetProperty = cSet, .GetProperty = cGet, .Init = cInit, .SubmitInput = cSub, .QueryOutput = cOut, .Drain = cDrain, .Terminate = cTerm };
static AMF_RESULT AMF_STD_CALL xInit(AMFContext* x, void* dev, AMF_DX_VERSION v) { (void)x; (void)v; return dev ? AMF_OK : AMF_NO_DEVICE; }
static AMF_RESULT AMF_STD_CALL xTerm(AMFContext* x) { (void)x; return AMF_OK; }
static amf_long AMF_STD_CALL xRel(AMFContext* x) { return rel(x); }
static AMF_RESULT AMF_STD_CALL xSurf(AMFContext* x, void* t, AMFSurface** s, AMFSurfaceObserver* o) { (void)x; (void)o; if (!t) return AMF_INVALID_POINTER; *s = (AMFSurface*)mk(&SV); return AMF_OK; }
static AMFContextVtbl XV = { .Release = xRel, .Terminate = xTerm, .InitDX11 = xInit, .CreateSurfaceFromDX11Native = xSurf };
static AMF_RESULT AMF_STD_CALL fCtx(AMFFactory* f, AMFContext** x) { (void)f; *x = (AMFContext*)mk(&XV); return AMF_OK; }
static AMF_RESULT AMF_STD_CALL fComp(AMFFactory* f, AMFContext* x, const wchar_t* id, AMFComponent** c) { (void)f; (void)x;
  const char* p = !wcscmp(id, AMFVideoEncoder_AV1) ? "av1" : !wcscmp(id, L"AMFVideoEncoderHW_HEVC") ? "hevc" : !wcscmp(id, L"AMFVideoEncoderVCE_AVC") ? "h264" : 0;
  if (!p) return AMF_NOT_SUPPORTED;
  char n[300]; snprintf(n, 300, "%s/%s.units", getenv("MOCK_STREAMS"), p); FILE* s = fopen(n, "rb"); if (!s) return AMF_FAIL;
  fread(off, 4, N + 1, s); stream = malloc(off[N]); fread(stream, 1, off[N], s); fclose(s);
  inited = drained = queued = out = 0; *c = (AMFComponent*)mk(&CV); return AMF_OK; }
static AMFFactoryVtbl FV = { .CreateContext = fCtx, .CreateComponent = fComp };
static AMFFactory F = { &FV };
__declspec(dllexport) AMF_RESULT AMFQueryVersion(amf_uint64* v) { *v = AMF_MAKE_FULL_VERSION(1, 4, 36, 0); return AMF_OK; }
__declspec(dllexport) AMF_RESULT AMFInit(amf_uint64 v, AMFFactory** f) { if (v > AMF_MAKE_FULL_VERSION(1, 4, 36, 0)) return AMF_NOT_SUPPORTED; *f = &F; return AMF_OK; }
