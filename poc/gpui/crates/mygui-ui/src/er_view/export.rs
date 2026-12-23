use super::*;

impl ErView {
    pub(super) fn export(&mut self, png: bool, cx: &mut Context<Self>) {
        let Some(map) = self.map.clone() else { return };
        let path =
            cx.prompt_for_new_path(&crate::tab::downloads_dir(), Some(if png { "mapa.png" } else { "mapa.svg" }));
        cx.spawn(async move |this, cx| {
            let Ok(Ok(Some(path))) = path.await else { return };
            let result = cx
                .background_spawn(async move {
                    let svg = er::svg(&map.tables, &map.relations, &map.layout);
                    let bytes = if png { raster(&svg)? } else { svg.into_bytes() };
                    std::fs::write(path, bytes).map_err(|e| e.to_string())
                })
                .await;
            _ = this.update(cx, |v, cx| {
                v.message = match result {
                    Ok(()) => "Mapa exportado".into(),
                    Err(e) => format!("Não exportou o mapa: {e}"),
                };
                cx.notify();
            });
        })
        .detach();
    }
}

fn raster(svg: &str) -> Result<Vec<u8>, String> {
    use resvg::{tiny_skia, usvg};
    let mut fonts = usvg::fontdb::Database::new();
    fonts.load_system_fonts();
    let options = usvg::Options { fontdb: Arc::new(fonts), ..Default::default() };
    let tree = usvg::Tree::from_str(svg, &options).map_err(|e| e.to_string())?;
    // shortcut: PNG limitado a 16 milhões de pixels e 8192 px por lado, use SVG para mapas maiores sem redução.
    let size = tree.size();
    let scale =
        (16_000_000. / (size.width() * size.height())).sqrt().min(8192. / size.width().max(size.height())).min(1.);
    let mut pixels = tiny_skia::Pixmap::new(
        (size.width() * scale).floor().max(1.) as u32,
        (size.height() * scale).floor().max(1.) as u32,
    )
    .ok_or("Não foi possível alocar a imagem do mapa")?;
    resvg::render(&tree, tiny_skia::Transform::from_scale(scale, scale), &mut pixels.as_mut());
    pixels.encode_png().map_err(|e| e.to_string())
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn png_tem_assinatura_e_svg_invalido_falha() {
        let svg = er::svg(&[], &[], &Layout::default());
        assert!(raster(&svg).unwrap().starts_with(b"\x89PNG\r\n\x1a\n"));
        assert!(raster("inválido").is_err());
    }

    #[test]
    fn png_muito_largo_tem_alocacao_limitada() {
        let png = raster(r#"<svg xmlns="http://www.w3.org/2000/svg" width="100000" height="1"/>"#).unwrap();
        let width = u32::from_be_bytes(png[16..20].try_into().unwrap());
        let height = u32::from_be_bytes(png[20..24].try_into().unwrap());
        assert!(width <= 8192 && height >= 1);
        assert!(u64::from(width) * u64::from(height) <= 16_000_000);
    }
}
