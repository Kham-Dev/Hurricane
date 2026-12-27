// MSVC SEH guard around ID3D12Device2::CreatePipelineState for amdxc64.dll compiler faults.
// Keep the complete SEH frame in plain C so an exception never unwinds through Rust.
#define COBJMACROS
#include <windows.h>
#include <d3d12.h>
#include <stdint.h>

typedef struct HurricaneCompilerFault {
    uintptr_t instruction;
    uintptr_t module_base;
    uintptr_t read_address;
} HurricaneCompilerFault;

// Only catch known amdxc64 near-null read faults (< 64 KiB). Leave writes,
// execution faults, noncontinuable exceptions, and app faults to Windows.
int hurricane_compiler_filter(const EXCEPTION_RECORD *record, HMODULE compiler, HurricaneCompilerFault *fault) {
    MEMORY_BASIC_INFORMATION region;
    if (!compiler || !record || record->ExceptionCode != EXCEPTION_ACCESS_VIOLATION ||
        record->ExceptionFlags != 0 || record->NumberParameters < 2 ||
        record->ExceptionInformation[0] != 0 || record->ExceptionInformation[1] >= 0x10000 ||
        !VirtualQuery(record->ExceptionAddress, &region, sizeof(region)) ||
        region.Type != MEM_IMAGE || region.AllocationBase != (void *)compiler) {
        return EXCEPTION_CONTINUE_SEARCH;
    }
    fault->instruction = (uintptr_t)record->ExceptionAddress;
    fault->module_base = (uintptr_t)compiler;
    fault->read_address = record->ExceptionInformation[1];
    return EXCEPTION_EXECUTE_HANDLER;
}

static int filter(EXCEPTION_POINTERS *ep, HurricaneCompilerFault *fault) {
    if (ep->ExceptionRecord->ExceptionCode != EXCEPTION_ACCESS_VIOLATION)
        return EXCEPTION_CONTINUE_SEARCH;
    return hurricane_compiler_filter(ep->ExceptionRecord, GetModuleHandleW(L"amdxc64.dll"), fault);
}

HRESULT hurricane_guard_stream(ID3D12Device2 *device, const D3D12_PIPELINE_STATE_STREAM_DESC *desc,
                               REFIID iid, void **out, HurricaneCompilerFault *fault) {
    __try {
        return ID3D12Device2_CreatePipelineState(device, desc, iid, out);
    } __except (filter(GetExceptionInformation(), fault)) {
        *out = NULL;
        return E_FAIL;
    }
}
