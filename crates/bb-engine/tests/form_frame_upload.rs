//! Real form POST transport followed by response installation and frame load.
use bb_engine::{Page, PageConfig};
use bb_net::{Client, ClientConfig};
use bb_url::Url;
use std::io::{BufRead, BufReader, Read, Write};
use std::net::TcpListener;
use std::time::{Duration, Instant};

#[test]
fn scripted_live_file_selection_posts_to_a_frame_and_loads_its_real_response() {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    listener.set_nonblocking(true).unwrap();
    let address = listener.local_addr().unwrap();
    let server = std::thread::spawn(move || {
        let deadline = Instant::now() + Duration::from_secs(10);
        let mut socket = loop {
            match listener.accept() {
                Ok((socket, _)) => break socket,
                Err(error) if error.kind() == std::io::ErrorKind::WouldBlock => {
                    assert!(Instant::now() < deadline, "form upload did not reach HTTP");
                    std::thread::sleep(Duration::from_millis(2));
                }
                Err(error) => panic!("{error}"),
            }
        };
        // An accepted socket inherits the listener's non-blocking mode on Windows.
        socket.set_nonblocking(false).unwrap();
        socket.set_read_timeout(Some(Duration::from_secs(5))).unwrap();
        let mut reader = BufReader::new(&socket);
        let mut first = String::new();
        reader.read_line(&mut first).unwrap();
        assert!(first.starts_with("POST /upload "));
        let mut length = 0;
        let mut headers = Vec::new();
        loop {
            let mut line = String::new();
            assert_ne!(reader.read_line(&mut line).unwrap(), 0);
            if line == "\r\n" {
                break;
            }
            let (name, value) = line.split_once(':').unwrap();
            if name.eq_ignore_ascii_case("content-length") {
                length = value.trim().parse().unwrap()
            }
            headers.push((name.to_ascii_lowercase(), value.trim().to_string()));
        }
        assert!(headers.contains(&("origin".into(), format!("http://{address}"))));
        assert!(headers.contains(&("referer".into(), format!("http://{address}/source"))));
        let content_type = &headers.iter().find(|(name, _)| name == "content-type").unwrap().1;
        let boundary = content_type.strip_prefix("multipart/form-data; boundary=").unwrap();
        let mut body = vec![0; length];
        reader.read_exact(&mut body).unwrap();
        let expected = format!(
            "--{boundary}\r\nContent-Disposition: form-data; name=\"note\"\r\n\r\nactual value\r\n\
             --{boundary}\r\nContent-Disposition: form-data; name=\"upload\"; filename=\"real.bin\"\r\n\
             Content-Type: application/octet-stream\r\n\r\n"
        );
        let mut expected = expected.into_bytes();
        expected.extend_from_slice(&[0, 1, 128, 255]);
        expected.extend_from_slice(format!("\r\n--{boundary}--\r\n").as_bytes());
        assert_eq!(body, expected);
        let response = b"server saw real bytes\n<&>";
        write!(socket,"HTTP/1.1 200 OK\r\nContent-Type: text/plain; charset=UTF-8\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",response.len()).unwrap();
        socket.write_all(response).unwrap();
    });
    let client = Client::new(ClientConfig { no_proxy_env: true, ..Default::default() });
    let url = Url::parse(&format!("http://{address}/source")).unwrap();
    let html = r#"<!doctype html>
      <form id=form action=/upload method=post enctype=multipart/form-data target=result>
        <input type=hidden name=note value="actual value"><input id=file type=file name=upload required>
      </form><iframe id=frame name=result></iframe><p id=out>pending</p>
      <script>
      setTimeout(function(){
        var transfer=new DataTransfer(),input=document.getElementById('file'),form=document.getElementById('form');
        input.files=transfer.files;
        transfer.items.add(new File([new Uint8Array([0,1,128,255])],'real.bin',{type:'application/octet-stream'}));
        form.submit();
        transfer.items.clear();
        document.getElementById('frame').onload=function(){
          document.getElementById('out').textContent=this.contentDocument.body.textContent;
        };
      },0);
      </script>"#;
    let mut page = Page::from_html(&client, html, &url, PageConfig::default(), 200, false);
    let output = |page: &Page| page.doc.text_content(page.doc.get_element_by_id("out").unwrap());
    let deadline = Instant::now() + Duration::from_secs(10);
    while output(&page) == "pending" && Instant::now() < deadline {
        page.run_scripts();
        std::thread::sleep(Duration::from_millis(2));
    }
    assert_eq!(output(&page), "server saw real bytes\n<&>");
    assert!(page.take_script_submission().is_none(), "a frame target must not navigate the top page");
    server.join().unwrap();
}
