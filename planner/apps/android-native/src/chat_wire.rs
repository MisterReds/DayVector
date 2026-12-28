//! A cancelable transport for the two response paths. Each job owns one client
//! and one current-thread runtime. All reads share the existing bounded SSE
//! parser. Dropping a wait drops the HTTP future, without detaching a worker.
use super::{read_completion, response_error, Completion, NETWORK, R, STOPPED, TIMEOUT};
use std::{
    future::Future,
    io::{self, Read},
    sync::atomic::{AtomicBool, Ordering},
    time::Duration,
};

const POLL: Duration = Duration::from_millis(120);

/// Saving a complete answer and cancelling it are mutually exclusive.
#[derive(Default)]
pub(crate) struct ReplyGate(AtomicBool);
impl ReplyGate {
    pub(crate) fn claim(&self) -> bool {
        !self.0.swap(true, Ordering::AcqRel)
    }
}
pub(super) struct Transport {
    client: reqwest::Client,
    runtime: tokio::runtime::Runtime,
}
impl Transport {
    pub(super) fn new(client: reqwest::Client) -> R<Self> {
        let runtime = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .map_err(|_| NETWORK)?;
        Ok(Self { client, runtime })
    }
    fn wait<T>(&self, stop: &AtomicBool, request: impl Future<Output = T>) -> Option<T> {
        self.runtime.block_on(async move {
            // Pin the same request across short waits. Never retry a POST.
            let mut request = std::pin::pin!(request);
            while !stop.load(Ordering::Acquire) {
                if let Ok(outcome) = tokio::time::timeout(POLL, request.as_mut()).await {
                    return Some(outcome);
                }
            }
            None
        })
    }
    pub(super) fn stream(
        &self,
        endpoint: &str,
        access: &str,
        data: String,
        stop: &AtomicBool,
        progress: impl FnMut(&str),
    ) -> R<String> {
        self.exchange(endpoint, access, data, stop, progress)?
            .text_only()
    }

    pub(super) fn exchange(
        &self,
        endpoint: &str,
        access: &str,
        data: String,
        stop: &AtomicBool,
        progress: impl FnMut(&str),
    ) -> R<Completion> {
        let request = self
            .client
            .post(endpoint)
            .bearer_auth(access)
            .header("Content-Type", "application/json")
            .header("Accept", "text/event-stream")
            .body(data);
        let response = self
            .wait(stop, async move { request.send().await })
            .ok_or(STOPPED)?
            .map_err(|e| if e.is_timeout() { TIMEOUT } else { NETWORK })?;
        let status = response.status().as_u16();
        let reader = ResponseBody {
            client: self,
            stop,
            response,
            leftover: io::Cursor::new(Vec::new()),
        };
        let result = if status == 200 {
            read_completion(reader, progress)
        } else {
            let mut bytes = Vec::new();
            let _ = reader.take(16 * 1024).read_to_end(&mut bytes);
            Err(response_error(status, &bytes))
        };
        if stop.load(Ordering::Acquire) {
            Err(STOPPED)
        } else {
            result
        }
    }
}
struct ResponseBody<'a> {
    client: &'a Transport,
    stop: &'a AtomicBool,
    response: reqwest::Response,
    leftover: io::Cursor<Vec<u8>>,
}
impl Read for ResponseBody<'_> {
    fn read(&mut self, dst: &mut [u8]) -> io::Result<usize> {
        if dst.is_empty() {
            return Ok(0);
        }
        if self.stop.load(Ordering::Acquire) {
            return Err(io::Error::other(STOPPED));
        }
        let pending = self.leftover.read(dst)?;
        if pending > 0 {
            return Ok(pending);
        }
        loop {
            let chunk = self
                .client
                .wait(self.stop, self.response.chunk())
                .ok_or_else(|| io::Error::other(STOPPED))?
                .map_err(io::Error::other)?;
            let Some(bytes) = chunk else { return Ok(0) };
            if bytes.is_empty() {
                continue;
            }
            let n = bytes.len().min(dst.len());
            dst[..n].copy_from_slice(&bytes[..n]);
            if n < bytes.len() {
                let buf = self.leftover.get_mut();
                buf.clear();
                buf.extend_from_slice(&bytes[n..]);
                self.leftover.set_position(0);
            }
            return Ok(n);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::{
        io::{BufRead, BufReader, Write},
        net::{TcpListener, TcpStream},
        sync::{mpsc, Arc},
        thread,
        time::Instant,
    };
    fn local() -> Transport {
        Transport::new(
            reqwest::Client::builder()
                .no_proxy()
                .timeout(Duration::from_secs(6))
                .build()
                .unwrap(),
        )
        .unwrap()
    }
    fn request(listener: &TcpListener) -> TcpStream {
        listener.set_nonblocking(true).unwrap();
        let deadline = Instant::now() + Duration::from_secs(7);
        let mut stream = loop {
            match listener.accept() {
                Ok((stream, _)) => break stream,
                Err(e) if e.kind() == io::ErrorKind::WouldBlock && Instant::now() < deadline => {
                    thread::sleep(Duration::from_millis(10));
                }
                Err(e) => panic!("No request reached local test server: {e}"),
            }
        };
        stream.set_nonblocking(false).unwrap();
        stream
            .set_read_timeout(Some(Duration::from_secs(5)))
            .unwrap();
        let mut reader = BufReader::new(&mut stream);
        let mut line = String::new();
        reader.read_line(&mut line).unwrap();
        assert_eq!(line.trim(), "POST /responses HTTP/1.1");
        loop {
            line.clear();
            assert!(reader.read_line(&mut line).unwrap() > 0);
            if line == "\r\n" {
                break;
            }
        }
        let mut data = [0; 2];
        reader.read_exact(&mut data).unwrap();
        assert_eq!(&data, b"{}");
        stream
    }
    #[test]
    fn cancellation_interrupts_headers_and_stream_without_resubmission() {
        for partial in [false, true] {
            let l = TcpListener::bind("127.0.0.1:0").unwrap();
            let url = format!("http://{}/responses", l.local_addr().unwrap());
            let stop = Arc::new(AtomicBool::new(false));
            let flag = stop.clone();
            let (show, shown) = mpsc::channel();
            let (tx, rx) = mpsc::channel();
            let worker = thread::spawn(move || {
                let response = local().stream(&url, "fixture", "{}".into(), &flag, |delta| {
                    show.send(delta.to_owned()).unwrap()
                });
                tx.send(response).unwrap();
            });
            let mut stream = request(&l);
            if partial {
                stream.write_all(b"HTTP/1.1 200 OK\r\nConnection: close\r\nContent-Type: text/event-stream\r\n\r\ndata: {\"type\":\"response.output_text.delta\",\"delta\":\"first\"}\n\n").unwrap();
                assert_eq!(shown.recv_timeout(Duration::from_secs(4)).unwrap(), "first");
            }
            thread::sleep(POLL * 2);
            let start = Instant::now();
            stop.store(true, Ordering::Release);
            let answer = rx.recv_timeout(Duration::from_secs(2)).unwrap();
            assert_eq!(answer, Err(STOPPED));
            eprintln!(
                "Cancelled {} after {:?} while server was still waiting",
                if partial { "stream" } else { "headers" },
                start.elapsed()
            );
            worker.join().unwrap();
            l.set_nonblocking(true).unwrap();
            assert!(matches!(l.accept(),Err(e) if e.kind()==io::ErrorKind::WouldBlock));
        }
    }
    #[test]
    fn the_same_transport_accepts_parallel_streams_and_split_utf8() {
        let l = TcpListener::bind("127.0.0.1:0").unwrap();
        let url = format!("http://{}/responses", l.local_addr().unwrap());
        let text = "Тест".repeat(3800);
        let stream=format!("data: {{\"type\":\"response.output_text.delta\",\"delta\":\"{text}\"}}\n\ndata: {{\"type\":\"response.completed\"}}\n\n");
        let client = local();
        thread::scope(|scope| {
            for _ in 0..3 {
                scope.spawn(|| {
                    let mut shown = String::new();
                    let r = client
                        .stream(&url, "fixture", "{}".into(), &AtomicBool::new(false), |x| {
                            shown.push_str(x)
                        })
                        .unwrap();
                    assert_eq!(shown, text);
                    assert_eq!(r, text);
                });
            }
            for _ in 0..3 {
                let mut s = request(&l);
                write!(s,"HTTP/1.1 200 OK\r\nContent-Length: {}\r\nConnection: close\r\nContent-Type: text/event-stream\r\n\r\n",stream.len()).unwrap();
                for c in stream.as_bytes().chunks(1023) {
                    s.write_all(c).unwrap();
                }
            }
        });
    }
    #[test]
    fn a_new_request_can_be_stopped_before_sending_and_has_one_terminal_owner() {
        let l = TcpListener::bind("127.0.0.1:0").unwrap();
        let url = format!("http://{}/responses", l.local_addr().unwrap());
        assert_eq!(
            local().stream(
                &url,
                "fixture",
                "{}".into(),
                &AtomicBool::new(true),
                |_| panic!()
            ),
            Err(STOPPED)
        );
        l.set_nonblocking(true).unwrap();
        assert!(matches!(l.accept(),Err(e) if e.kind()==io::ErrorKind::WouldBlock));
        let gate = ReplyGate::default();
        thread::scope(|s| {
            let cancel = s.spawn(|| gate.claim());
            let save = gate.claim();
            assert_ne!(save, cancel.join().unwrap());
            assert!(!gate.claim());
        });
    }
}
