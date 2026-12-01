//! Native DOM selection reaches script FileLists and real multipart transport.
use std::io::{BufRead, BufReader, Read, Write};
use std::net::TcpListener;
use std::time::{Duration, Instant};

use bb_dom::SelectedFile;
use bb_engine::{Page, PageConfig};
use bb_net::{Client, ClientConfig};
use bb_url::Url;

#[test]
fn native_file_selection_is_uploaded_with_real_bytes_and_original_file_identity() {
    run_upload(true, false);
}

#[test]
fn live_data_transfer_selection_is_uploaded_with_real_bytes_and_original_file_identity() {
    run_upload(false, false);
}

#[test]
fn structured_cloned_file_selection_is_uploaded_after_its_source_store_is_cleared() {
    run_upload(false, true);
}

fn run_upload(native: bool, clone: bool) {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    listener.set_nonblocking(true).unwrap();
    let address = listener.local_addr().unwrap();
    let server = std::thread::spawn(move || {
        let deadline = Instant::now() + Duration::from_secs(10);
        let mut socket = loop {
            match listener.accept() {
                Ok((socket, _)) => break socket,
                Err(error) if error.kind() == std::io::ErrorKind::WouldBlock => {
                    assert!(Instant::now() < deadline, "file upload never reached HTTP");
                    std::thread::sleep(Duration::from_millis(2));
                }
                Err(error) => panic!("{error}"),
            }
        };
        // On Windows an accepted socket inherits the listener's non-blocking mode, and a
        // read before the request arrives fails with WouldBlock: read blocking, with a timeout.
        socket.set_nonblocking(false).unwrap();
        socket.set_read_timeout(Some(Duration::from_secs(5))).unwrap();
        let mut reader = BufReader::new(&socket);
        let mut first = String::new();
        reader.read_line(&mut first).unwrap();
        assert!(first.starts_with("POST /upload "));
        let (mut length, mut content_type) = (0, String::new());
        loop {
            let mut line = String::new();
            assert_ne!(reader.read_line(&mut line).unwrap(), 0);
            if line == "\r\n" {
                break;
            }
            if let Some((name, value)) = line.split_once(':') {
                match name.to_ascii_lowercase().as_str() {
                    "content-length" => length = value.trim().parse().unwrap(),
                    "content-type" => content_type = value.trim().to_string(),
                    _ => {}
                }
            }
        }
        assert!(content_type.starts_with("multipart/form-data; boundary="));
        let mut body = vec![0; length];
        reader.read_exact(&mut body).unwrap();
        let text = String::from_utf8_lossy(&body);
        assert!(text.contains("name=\"upload\"; filename=\"first.bin\"\r\n"));
        assert!(text.contains("name=\"upload\"; filename=\"second.txt\"\r\n"));
        assert!(text.contains("Content-Type: text/plain\r\n\r\nactual text\r\n"));
        assert!(body.windows(8).any(|bytes| bytes == [13, 10, 13, 10, 0, 1, 128, 255]));
        socket.write_all(b"HTTP/1.1 200 OK\r\nContent-Length: 2\r\nConnection: close\r\n\r\nok").unwrap();
    });
    let client = Client::new(ClientConfig { no_proxy_env: true, ..Default::default() });
    let url = Url::parse(&format!("http://{address}/")).unwrap();
    let html = r#"<!doctype html><form id=form><input id=file type=file name=upload required multiple></form>
        <p id=out>pending</p><script>
        function upload(){
          var input=document.getElementById('file');
          if(!input.files.length){setTimeout(upload,10);return}
          try{
            var files=input.files,data=new FormData(document.getElementById('form'));
            if(files.length!==2 || data.getAll('upload')[1]!==files[1] ||
              files[0].lastModified!==1234 || !input.checkValidity() ||
              input.value!=='C:\\fakepath\\first.bin')throw Error('selected-file state was lost');
            fetch('/upload',{method:'POST',body:data}).then(function(response){return response.text()})
              .then(function(text){document.getElementById('out').textContent=text},
                function(error){document.getElementById('out').textContent=String(error)});
          }catch(error){document.getElementById('out').textContent=String(error)}
        }
        setTimeout(upload,0);
        </script>"#;
    let html = if native {
        html.to_string()
    } else {
        html.replace(
            "setTimeout(upload,0);",
            r#"
        var transfer=new DataTransfer();
        document.getElementById('file').files=transfer.files;
        transfer.items.add(new File([new Uint8Array([0,1,128,255])],'first.bin',{
          type:'application/octet-stream',lastModified:1234
        }));
        transfer.items.add(new File(['actual text'],'second.txt',{type:'text/plain',lastModified:5678}));
        setTimeout(upload,0);
    "#,
        )
    };
    let html = if clone {
        html.replace(
            "setTimeout(upload,0);",
            r#"
            var input=document.getElementById('file');
            input.files=structuredClone(input.files);
            transfer.items.clear();
            setTimeout(upload,0);
        "#,
        )
    } else {
        html
    };
    let mut page = Page::from_html(&client, &html, &url, PageConfig::default(), 200, false);
    let input = page.doc.get_element_by_id("file").unwrap();
    if native {
        assert!(page.doc.set_selected_files(
            input,
            vec![
                SelectedFile {
                    name: "first.bin".into(),
                    content_type: "application/octet-stream".into(),
                    bytes: vec![0, 1, 128, 255],
                    last_modified: 1234.0
                },
                SelectedFile {
                    name: "second.txt".into(),
                    content_type: "text/plain".into(),
                    bytes: b"actual text".to_vec(),
                    last_modified: 5678.0
                },
            ]
        ));
    }
    let output = |page: &Page| page.doc.text_content(page.doc.get_element_by_id("out").unwrap());
    let deadline = Instant::now() + Duration::from_secs(10);
    while output(&page) == "pending" && Instant::now() < deadline {
        std::thread::sleep(Duration::from_millis(2));
        page.run_scripts();
    }
    assert_eq!(output(&page), "ok");
    server.join().unwrap();
}
