import Foundation

// tools/prepare/: the app's own compile (ios-app/HyperCore/Engine/ShaderPrepCompile.swift, compiled into this program as it is) made callable from the C harness prep_proof.m.
// The harness is ONE executable that both prepares (through the Rust core, with the app's Swift compile) and plays (the host's own prewarm path), because Metal's compile cache belongs to the
// executable: two programs would not share it, as the app's preparation and its game do.

@_cdecl("proof_register_swift_compiler")
public func proofRegisterSwiftCompiler() { ShaderPrepCompile.register() }

@_cdecl("proof_swift_flags")
public func proofSwiftFlags() -> UInt32 { ShaderPrepCompile.flags }

/// One library through the app's compile: 0 ok, 2 error; *ms the time it took.
@_cdecl("proof_swift_compile")
public func proofSwiftCompile(_ bytes: UnsafeRawPointer, _ length: Int, _ sizeLevel: Int32, _ ms: UnsafeMutablePointer<Double>) -> Int32 {
    let r = ShaderPrepCompile.compile(source: Data(bytes: bytes, count: length), sizeLevel: sizeLevel != 0)
    ms.pointee = r.ms
    return r.error == nil ? 0 : 2
}
