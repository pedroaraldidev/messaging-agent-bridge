//! QR de pareamento em SVG, montado a partir da matriz de módulos (sem imagem nem fonte externa).

use std::fmt::Write as _;

use qrcode::{Color, QrCode};

/// Margem em módulos ao redor do código, exigida pelos leitores.
const QUIET_ZONE: usize = 4;

/// SVG do QR do `code`, com um retângulo por módulo escuro.
pub fn pairing_svg(code: &str) -> Result<String, String> {
    let qr = QrCode::new(code.as_bytes()).map_err(|e| format!("{e:?}"))?;
    let width = qr.width();
    let size = width + QUIET_ZONE * 2;

    let mut svg = String::new();
    // Viewbox em módulos: cada módulo é 1 unidade, e a leitura nítida vem de crispEdges.
    let _ = write!(
        svg,
        r##"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 {size} {size}" shape-rendering="crispEdges"><rect width="{size}" height="{size}" fill="#fff"/>"##
    );
    for (index, color) in qr.to_colors().into_iter().enumerate() {
        if color == Color::Dark {
            let x = index % width + QUIET_ZONE;
            let y = index / width + QUIET_ZONE;
            let _ = write!(
                svg,
                r##"<rect x="{x}" y="{y}" width="1" height="1" fill="#000"/>"##
            );
        }
    }
    svg.push_str("</svg>");
    Ok(svg)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn draws_a_square_svg_with_dark_modules() {
        let svg = pairing_svg("2@abc,def,ghi").expect("QR gerado");

        assert!(svg.starts_with("<svg "));
        assert!(svg.ends_with("</svg>"));
        assert!(svg.matches(r##"fill="#000""##).count() > 100);
    }

    #[test]
    fn same_code_gives_the_same_picture() {
        assert_eq!(pairing_svg("x").unwrap(), pairing_svg("x").unwrap());
        assert_ne!(pairing_svg("x").unwrap(), pairing_svg("y").unwrap());
    }
}
