// Exercise the production acceptance checks without asking an AI model to run.
@_cdecl("acceptsCandidate")
public func acceptsCandidate(_ rewrite: Bool, _ input: UnsafePointer<CChar>,
                             _ candidate: UnsafePointer<CChar>) -> Bool {
    let source = String(cString: input)
    let output = String(cString: candidate)
    return rewrite ? validRewrite(source, output) : validPolish(source, output)
}
