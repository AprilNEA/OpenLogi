use std::collections::BTreeMap;
use std::sync::Mutex;
use std::sync::mpsc::{Sender, channel};

use openlogi_core::binding::{ActionRingIcon, GridKey};
use openlogi_core::color::Rgb;
use openlogi_core::config::PictureRevisions;
use openlogi_device_registry::keypad::{MX_CREATIVE_KEYPAD_GRID, PanelPoint};
use openlogi_hid::{DeviceRoute, KeyDisplay};

use super::*;

/// A face with the picture at `path`.
pub(in super::super) fn face(path: &str) -> KeyFace {
    KeyFace::Styled(Arc::new(StyledFace {
        icon: Some(ActionRingIcon::Copy),
        label: None,
        background: Rgb::new(0, 0, 0),
        foreground: Rgb::WHITE,
        icon_color: Rgb::WHITE,
        gradient: None,
        image: Some(KeyPicture::of(
            Path::new(path),
            &PictureRevisions::default(),
        )),
        symbol: None,
        battery: None,
        caption: None,
        progress: None,
        highlight: false,
    }))
}

fn panel(faces: impl IntoIterator<Item = KeyFace>) -> [KeyDisplaySpec; 1] {
    [KeyDisplaySpec {
        route: DeviceRoute::Direct {
            vendor_id: 0x046d,
            product_id: 0xc354,
        },
        display: KeyDisplay {
            key_size: 8,
            origin: PanelPoint { x: 0, y: 0 },
            pitch: 8,
            grid: MX_CREATIVE_KEYPAD_GRID,
        },
        generation: 0,
        faces: GridKey::ALL
            .into_iter()
            .zip(faces)
            .collect::<BTreeMap<_, _>>(),
    }]
}

fn layer(size: u16) -> Option<PictureLayer> {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("red.png");
    image::RgbImage::from_pixel(8, 8, image::Rgb([0xe0, 0x10, 0x10]))
        .save(&path)
        .unwrap();
    read_picture(&path, size)
}

/// Pictures under `share/` hang until the sender is used or dropped; the
/// others are read at once.
fn with_a_stalled_share() -> (Sender<()>, Pictures) {
    let (answer, answered) = channel::<()>();
    let answered = Mutex::new(answered);
    let pictures = Pictures::read_with(move |path, size| {
        if path.starts_with("share") {
            let _ = answered.lock().unwrap().recv();
        }
        layer(size)
    });
    (answer, pictures)
}

/// Drives `pictures` until one more read is finished.
async fn next_picture(pictures: &mut Pictures) {
    tokio::time::timeout(Duration::from_secs(5), pictures.arrived())
        .await
        .expect("the picture's read reports a result within 5 s");
}

/// A picture is read once and its read ends once, however often either is
/// reported.
#[test]
fn a_picture_starts_and_finishes_one_read() {
    let picture: Wanted = (
        KeyPicture::of(Path::new("logo.png"), &PictureRevisions::default()),
        8,
    );
    let mut states = PictureStates::default();
    assert!(!states.finish(&picture, layer(8)), "no read was started");
    assert!(states.is_unread(&picture));

    assert!(states.start(picture.clone()));
    assert!(!states.start(picture.clone()), "already being read");
    assert!(states.is_reading(&picture));

    assert!(states.finish(&picture, layer(8)));
    assert!(!states.finish(&picture, None), "the read already ended");
    assert!(!states.start(picture.clone()), "already read");
    assert!(states.ready(&picture).is_some());
    assert_eq!(states.reading(), 0);
}

/// The key on the stalled share shows the rest of its face, the others are
/// complete, and the picture is drawn once the share answers.
#[tokio::test]
async fn a_stalled_picture_leaves_only_its_own_key_incomplete() {
    let (answer, mut pictures) = with_a_stalled_share();
    let stalled = face("share/logo.png");
    let specs = panel([stalled.clone(), face("local.png"), KeyFace::Blank]);

    let drawable = pictures.drawable(&specs).await;
    assert_eq!(
        drawable,
        panel([stalled.without_picture(), face("local.png"), KeyFace::Blank])
    );
    let again = Instant::now();
    assert_eq!(pictures.drawable(&specs).await, drawable);
    assert!(
        again.elapsed() < PATIENCE,
        "a picture that hangs delays the panel only once"
    );

    answer.send(()).unwrap();
    next_picture(&mut pictures).await;
    assert_eq!(pictures.drawable(&specs).await, specs);
    assert!(pictures.layer(&stalled, 8).is_some());
}

/// However many pictures the panels want, at most [`MAX_READS`] threads hang,
/// and the pictures that had to wait are read once there is room.
#[tokio::test]
async fn hanging_reads_are_bounded_and_the_rest_catch_up() {
    let (answer, mut pictures) = with_a_stalled_share();
    let specs = panel((0..9).map(|key| face(&format!("share/{key}.png"))));

    pictures.drawable(&specs).await;
    assert_eq!(pictures.states.reading(), MAX_READS);

    drop(answer);
    assert_eq!(pictures.drawable(&specs).await.len(), 1);
    while pictures.states.reading() > 0 {
        next_picture(&mut pictures).await;
        pictures.drawable(&specs).await;
    }
    assert_eq!(pictures.drawable(&specs).await, specs);
}

/// A share that failed a read and came back: the key wanted the picture with
/// another version in between, so the first one is read again.
#[tokio::test]
async fn an_unreadable_picture_is_read_again_once_it_was_not_wanted() {
    let (gone, was_gone) = channel::<()>();
    let was_gone = Mutex::new(was_gone);
    let mut pictures = Pictures::read_with(move |_, size| {
        was_gone
            .lock()
            .unwrap()
            .try_recv()
            .is_err()
            .then(|| layer(size))?
    });
    let specs = panel([face("logo.png")]);

    gone.send(()).unwrap();
    assert_eq!(
        pictures.drawable(&specs).await,
        panel([face("logo.png").without_picture()])
    );
    pictures.drawable(&panel([KeyFace::Blank])).await;
    assert_eq!(pictures.drawable(&specs).await, specs);
}

#[tokio::test]
async fn the_pictures_kept_stay_bounded() {
    let mut pictures = Pictures::read_with(|_, _| layer(1));
    for batch in 0..(MAX_PICTURES / 9 + 3) {
        let specs = panel((0..9).map(|key| face(&format!("{batch}/{key}.png"))));
        assert_eq!(pictures.drawable(&specs).await, specs);
        assert!(pictures.states.0.len() <= MAX_PICTURES + 9);
    }
}
