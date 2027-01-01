//! Screenshots. Only the user can take one: with a key, or over the socket that belongs to
//! them. Clients have no way to see each other, and there is no protocol here to ask for it.

use crate::render::Picture;
use std::{
    ffi::OsString,
    fs::{self, File, OpenOptions},
    io::{self, BufWriter, Write},
    os::unix::fs::OpenOptionsExt,
    path::{Path, PathBuf},
};

/// Saves a picture where the user asked for it, or in the pictures folder. Nobody else can
/// read the file, and no existing one is replaced.
pub fn save(picture: &Picture, path: Option<&str>) -> Result<PathBuf, String> {
    let (path, file) = match path {
        Some(path) => {
            let path = PathBuf::from(path);
            if !path.is_absolute() {
                return Err(format!("{}: the path must be absolute", path.display()));
            }
            let file = create(&path).map_err(|error| format!("{}: {error}", path.display()))?;
            (path, file)
        }
        None => {
            let folder = folder(
                std::env::var_os("XDG_PICTURES_DIR"),
                std::env::var_os("HOME"),
            )
            .ok_or("there is no folder for screenshots, since HOME is not set")?;
            create_dated(&folder, &timestamp())
                .map_err(|error| format!("{}: {error}", folder.display()))?
        }
    };
    write_png(picture, file).map_err(|error| {
        // Half a picture is of no use.
        let _ = fs::remove_file(&path);
        format!("{}: {error}", path.display())
    })?;
    Ok(path)
}

fn create(path: &Path) -> io::Result<File> {
    OpenOptions::new()
        .write(true)
        .create_new(true)
        .mode(0o600)
        .open(path)
}

fn folder(pictures: Option<OsString>, home: Option<OsString>) -> Option<PathBuf> {
    let absolute = |path: OsString| Some(PathBuf::from(path)).filter(|path| path.is_absolute());
    if let Some(pictures) = pictures.and_then(absolute) {
        return Some(pictures);
    }
    let home = home.and_then(absolute)?;
    let pictures = home.join("Pictures");
    Some(if pictures.is_dir() { pictures } else { home })
}

fn create_dated(folder: &Path, time: &str) -> io::Result<(PathBuf, File)> {
    for number in 1..=1000 {
        let name = match number {
            1 => format!("moss-{time}.png"),
            number => format!("moss-{time}-{number}.png"),
        };
        let path = folder.join(name);
        match create(&path) {
            Ok(file) => return Ok((path, file)),
            Err(error) if error.kind() == io::ErrorKind::AlreadyExists => {}
            Err(error) => return Err(error),
        }
    }
    Err(io::ErrorKind::AlreadyExists.into())
}

/// The local date and time, in a form that sorts.
fn timestamp() -> String {
    // SAFETY: both calls only write to the memory given to them, which is large enough, and
    // an all-zero `tm` is a valid value.
    unsafe {
        let now = libc::time(std::ptr::null_mut());
        let mut local = std::mem::zeroed::<libc::tm>();
        if libc::localtime_r(&now, &mut local).is_null() {
            return now.to_string();
        }
        format!(
            "{:04}-{:02}-{:02}-{:02}{:02}{:02}",
            local.tm_year + 1900,
            local.tm_mon + 1,
            local.tm_mday,
            local.tm_hour,
            local.tm_min,
            local.tm_sec
        )
    }
}

fn write_png(picture: &Picture, file: File) -> Result<(), png::EncodingError> {
    let mut writer = BufWriter::new(file);
    let mut encoder = png::Encoder::new(&mut writer, picture.width, picture.height);
    encoder.set_color(png::ColorType::Rgb);
    encoder.set_depth(png::BitDepth::Eight);
    encoder.set_compression(png::Compression::Fast);
    let mut image = encoder.write_header()?;
    let colors: Vec<u8> = picture
        .pixels
        .as_chunks::<4>()
        .0
        .iter()
        .flat_map(|[red, green, blue, _]| [*red, *green, *blue])
        .collect();
    image.write_image_data(&colors)?;
    image.finish()?;
    writer.flush()?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::os::unix::fs::PermissionsExt;

    fn test_folder(name: &str) -> PathBuf {
        let folder = std::env::temp_dir().join(format!("moss-{name}-{}", std::process::id()));
        let _ = fs::remove_dir_all(&folder);
        fs::create_dir_all(&folder).unwrap();
        folder
    }

    fn checkered() -> Picture {
        Picture {
            width: 3,
            height: 2,
            pixels: (0..6).flat_map(|i| [i * 40, 255 - i, 7, 0]).collect(),
        }
    }

    #[test]
    fn a_picture_survives_being_saved_and_is_private() {
        let folder = test_folder("picture");
        let path = folder.join("a.png");
        let saved = save(&checkered(), path.to_str()).unwrap();
        assert_eq!(saved, path);
        let mode = fs::metadata(&path).unwrap().permissions().mode();
        assert_eq!(mode & 0o777, 0o600);
        let decoder = png::Decoder::new(io::BufReader::new(File::open(&path).unwrap()));
        let mut reader = decoder.read_info().unwrap();
        let mut pixels = vec![0; reader.output_buffer_size().unwrap()];
        let info = reader.next_frame(&mut pixels).unwrap();
        assert_eq!((info.width, info.height), (3, 2));
        let expected: Vec<u8> = (0..6).flat_map(|i| [i * 40, 255 - i, 7]).collect();
        assert_eq!(pixels, expected);
        // A second one does not replace it, and a path that depends on the folder the
        // compositor runs in is refused.
        assert!(save(&checkered(), path.to_str()).is_err());
        assert!(save(&checkered(), Some("a.png")).is_err());
        assert!(save(&checkered(), Some("/no/such/folder/a.png")).is_err());
        fs::remove_dir_all(folder).unwrap();
    }

    #[test]
    fn screenshots_within_a_second_get_their_own_names() {
        let folder = test_folder("dated");
        let names: Vec<String> = (0..3)
            .map(|_| create_dated(&folder, "now").unwrap().0)
            .map(|path| path.file_name().unwrap().to_str().unwrap().to_owned())
            .collect();
        assert_eq!(names, ["moss-now.png", "moss-now-2.png", "moss-now-3.png"]);
        fs::remove_dir_all(folder).unwrap();
        assert_eq!(timestamp().len(), "2026-12-24-093842".len());
    }

    #[test]
    fn the_pictures_folder_is_used_if_there_is_one() {
        let home = test_folder("home");
        let find = |pictures: Option<&str>| {
            folder(pictures.map(Into::into), Some(home.clone().into())).unwrap()
        };
        assert_eq!(find(None), home);
        fs::create_dir(home.join("Pictures")).unwrap();
        assert_eq!(find(None), home.join("Pictures"));
        assert_eq!(find(Some("relative")), home.join("Pictures"));
        assert_eq!(find(Some("/srv/shots")), Path::new("/srv/shots"));
        assert_eq!(folder(None, None), None);
        fs::remove_dir_all(home).unwrap();
    }
}
