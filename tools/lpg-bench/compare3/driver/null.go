package main

import (
	"bufio"
	"encoding/binary"
	"errors"
	"fmt"
	"io"
	"net"
	"os"
	"strconv"
	"strings"
)

// The null server speaks the part of Bolt 5.2 that the driver uses (Bolt
// documentation, "Bolt Protocol message specification" and "PackStream") and
// does no work: `null ROWS FIELDS` as the query text answers ROWS records of
// FIELDS fields, integers and strings of 16 bytes in turn, encoded once per
// connection. The time of an operation against it is the driver's and the
// loopback socket's.

const (
	msgHello     = 0x01
	msgGoodbye   = 0x02
	msgReset     = 0x0F
	msgRun       = 0x10
	msgBegin     = 0x11
	msgCommit    = 0x12
	msgRollback  = 0x13
	msgDiscard   = 0x2F
	msgPull      = 0x3F
	msgTelemetry = 0x54
	msgLogon     = 0x6A
	msgLogoff    = 0x6B
	msgSuccess   = 0x70
	msgRecord    = 0x71

	// The largest chunk of a message.
	chunkLimit = 0xFFFF
)

// nullServer listens on a free loopback port, prints the address and serves
// until its standard input ends. `fetch` is the driver's fetch size: a pull
// answers at most so many records.
func nullServer(fetch string) error {
	limit, err := strconv.Atoi(fetch)
	if err != nil || limit < 1 {
		return fmt.Errorf("the fetch size %q is not a positive number", fetch)
	}
	l, err := net.Listen("tcp", "127.0.0.1:0")
	if err != nil {
		return err
	}
	fmt.Println("bolt", l.Addr())
	go func() {
		_, _ = io.Copy(io.Discard, os.Stdin)
		os.Exit(0)
	}()
	for {
		c, err := l.Accept()
		if err != nil {
			return err
		}
		go func() {
			defer c.Close()
			if err := serveNull(c, limit); err != nil && !errors.Is(err, io.EOF) {
				fmt.Fprintln(os.Stderr, "null server:", err)
			}
		}()
	}
}

func serveNull(c io.ReadWriter, fetch int) error {
	in, out := bufio.NewReader(c), bufio.NewWriterSize(c, 1<<16)
	var hello [20]byte
	if _, err := io.ReadFull(in, hello[:]); err != nil {
		return err
	}
	if binary.BigEndian.Uint32(hello[:4]) != 0x6060B017 {
		return errors.New("not a Bolt client")
	}
	if _, err := c.Write([]byte{0, 0, 2, 5}); err != nil {
		return err
	}
	answers := map[string]*answer{}
	var current *answer
	left := 0
	for {
		m, err := readMessage(in)
		if err != nil {
			return err
		}
		if len(m) < 2 {
			return fmt.Errorf("a message of %d bytes", len(m))
		}
		reply := success()
		switch m[1] {
		case msgHello:
			reply = success("server", "Neo4j/5.2.0", "connection_id", "null")
		case msgGoodbye:
			return nil
		case msgRun:
			text, err := unpackString(m[2:])
			if err != nil {
				return err
			}
			if current = answers[text]; current == nil {
				if current, err = newAnswer(text); err != nil {
					return err
				}
				answers[text] = current
			}
			left = current.rows
			reply = current.header
		case msgPull:
			if current == nil {
				return errors.New("a pull without a run")
			}
			n := min(left, fetch)
			for range n {
				if _, err := out.Write(current.record); err != nil {
					return err
				}
			}
			if left -= n; left > 0 {
				reply = chunked(append([]byte{0xB1, msgSuccess, 0xA1}, append(packString("has_more"), 0xC3)...))
			} else {
				reply = success("type", "r", "db", "null")
			}
		case msgLogon, msgLogoff, msgReset, msgBegin, msgCommit, msgRollback, msgDiscard, msgTelemetry:
		default:
			return fmt.Errorf("an unexpected message 0x%02X", m[1])
		}
		if _, err := out.Write(reply); err != nil {
			return err
		}
		// Answers to pipelined messages leave together.
		if in.Buffered() == 0 {
			if err := out.Flush(); err != nil {
				return err
			}
		}
	}
}

type answer struct {
	rows           int
	header, record []byte
}

func newAnswer(text string) (*answer, error) {
	var rows, fields int
	if _, err := fmt.Sscanf(text, "null %d %d", &rows, &fields); err != nil || rows < 0 || fields < 1 || fields > 15 {
		return nil, fmt.Errorf("the null server answers `null ROWS FIELDS`, not %q", text)
	}
	header := append([]byte{0xB1, msgSuccess, 0xA1}, packString("fields")...)
	header = append(header, 0x90|byte(fields))
	record := []byte{0xB1, msgRecord, 0x90 | byte(fields)}
	for i := range fields {
		header = append(header, packString("f"+strconv.Itoa(i))...)
		if i%2 == 0 {
			// A 64-bit integer, as an SNB identifier.
			record = append(record, 0xCB)
			record = binary.BigEndian.AppendUint64(record, 1<<40+uint64(i))
		} else {
			record = append(record, packString(strings.Repeat("x", 16))...)
		}
	}
	return &answer{rows: rows, header: chunked(header), record: chunked(record)}, nil
}

// success is a SUCCESS message with string metadata, key and value in turn.
func success(pairs ...string) []byte {
	m := []byte{0xB1, msgSuccess, 0xA0 | byte(len(pairs)/2)}
	for _, p := range pairs {
		m = append(m, packString(p)...)
	}
	return chunked(m)
}

func packString(s string) []byte {
	if len(s) < 16 {
		return append([]byte{0x80 | byte(len(s))}, s...)
	}
	if len(s) > 0xFF {
		panic("the null server packs short strings only")
	}
	return append([]byte{0xD0, byte(len(s))}, s...)
}

func unpackString(b []byte) (string, error) {
	if len(b) == 0 {
		return "", io.ErrUnexpectedEOF
	}
	var size, at int
	switch m := b[0]; {
	case m&0xF0 == 0x80:
		size, at = int(m&0x0F), 1
	case m == 0xD0 && len(b) >= 2:
		size, at = int(b[1]), 2
	case m == 0xD1 && len(b) >= 3:
		size, at = int(binary.BigEndian.Uint16(b[1:])), 3
	default:
		return "", fmt.Errorf("the marker 0x%02X is not a short string", m)
	}
	if len(b) < at+size {
		return "", io.ErrUnexpectedEOF
	}
	return string(b[at : at+size]), nil
}

// chunked frames a message of at most one chunk.
func chunked(m []byte) []byte {
	if len(m) > chunkLimit {
		panic("the null server sends messages of one chunk")
	}
	b := binary.BigEndian.AppendUint16(make([]byte, 0, len(m)+4), uint16(len(m)))
	b = append(b, m...)
	return append(b, 0, 0)
}

// readMessage joins the chunks of the next message; empty ones before it are
// keep-alives.
func readMessage(in *bufio.Reader) ([]byte, error) {
	var m []byte
	for {
		var size [2]byte
		if _, err := io.ReadFull(in, size[:]); err != nil {
			return nil, err
		}
		n := int(binary.BigEndian.Uint16(size[:]))
		if n == 0 {
			if len(m) > 0 {
				return m, nil
			}
			continue
		}
		at := len(m)
		m = append(m, make([]byte, n)...)
		if _, err := io.ReadFull(in, m[at:]); err != nil {
			return nil, err
		}
	}
}
