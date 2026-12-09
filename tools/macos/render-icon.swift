// Desenha um SVG num PNG quadrado com fundo transparente, deixando a margem da grade de ícones
// do macOS (o corpo ocupa 824 de 1024 px). Usado por tools/make-macos-dmg.sh; precisa de
// macOS 14+ (o NSImage passou a ler SVG nessa versão).
//
//   swift tools/macos/render-icon.swift <entrada.svg> <saida.png> <lado-em-px>
import AppKit

let args = CommandLine.arguments
guard args.count == 4, let side = Int(args[3]), side > 0 else {
    FileHandle.standardError.write(Data("uso: render-icon.swift <entrada.svg> <saida.png> <lado>\n".utf8))
    exit(2)
}
guard let image = NSImage(contentsOfFile: args[1]) else {
    FileHandle.standardError.write(Data("não consegui ler \(args[1]) (precisa de macOS 14+ para SVG)\n".utf8))
    exit(1)
}
guard let rep = NSBitmapImageRep(
    bitmapDataPlanes: nil, pixelsWide: side, pixelsHigh: side, bitsPerSample: 8,
    samplesPerPixel: 4, hasAlpha: true, isPlanar: false,
    colorSpaceName: .deviceRGB, bytesPerRow: 0, bitsPerPixel: 0)
else { exit(1) }

NSGraphicsContext.saveGraphicsState()
NSGraphicsContext.current = NSGraphicsContext(bitmapImageRep: rep)
let full = CGFloat(side)
let body = full * 824 / 1024
let margin = (full - body) / 2
image.draw(in: NSRect(x: margin, y: margin, width: body, height: body))
NSGraphicsContext.restoreGraphicsState()

guard let png = rep.representation(using: .png, properties: [:]) else { exit(1) }
do {
    try png.write(to: URL(fileURLWithPath: args[2]))
} catch {
    FileHandle.standardError.write(Data("não consegui gravar \(args[2]): \(error)\n".utf8))
    exit(1)
}
