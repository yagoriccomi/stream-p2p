// TURN server listening on TCP only (pion/turn v4), for e2e/native-1a.js --relay-tcp: the
// client-to-server leg is TCP while relayed addresses stay UDP. Nothing answers UDP on -port, so
// a client that tries UDP first must fall back.
// -tls-port with -cert/-key adds a TURN-over-TLS listener (e2e/native-1a.js --relay-tls).
// Build: cd e2e/turn-tcp && go build -o ~/go/bin/sp2p-turn-tcp.exe .
package main

import (
	"crypto/tls"
	"flag"
	"log"
	"net"
	"os"
	"os/signal"
	"strconv"
	"strings"

	"github.com/pion/turn/v4"
)

func main() {
	ip := flag.String("public-ip", "127.0.0.1", "relay address")
	port := flag.Int("port", 3478, "TCP port")
	users := flag.String("users", "", "user=pass,...")
	realm := flag.String("realm", "pion.ly", "realm")
	tlsPort := flag.Int("tls-port", 0, "TLS port (0: none)")
	cert := flag.String("cert", "", "TLS certificate (PEM)")
	key := flag.String("key", "", "TLS key (PEM)")
	flag.Parse()
	keys := map[string][]byte{}
	for _, kv := range strings.Split(*users, ",") {
		if u, p, ok := strings.Cut(kv, "="); ok {
			keys[u] = turn.GenerateAuthKey(u, *realm, p)
		}
	}
	l, err := net.Listen("tcp4", "0.0.0.0:"+strconv.Itoa(*port))
	if err != nil {
		log.Fatal(err)
	}
	gen := &turn.RelayAddressGeneratorStatic{RelayAddress: net.ParseIP(*ip), Address: "0.0.0.0"}
	listeners := []turn.ListenerConfig{{Listener: l, RelayAddressGenerator: gen}}
	if *tlsPort != 0 {
		c, err := tls.LoadX509KeyPair(*cert, *key)
		if err != nil {
			log.Fatal(err)
		}
		tl, err := tls.Listen("tcp4", "0.0.0.0:"+strconv.Itoa(*tlsPort), &tls.Config{Certificates: []tls.Certificate{c}})
		if err != nil {
			log.Fatal(err)
		}
		listeners = append(listeners, turn.ListenerConfig{Listener: tl, RelayAddressGenerator: gen})
	}
	s, err := turn.NewServer(turn.ServerConfig{
		Realm: *realm,
		AuthHandler: func(u, _ string, _ net.Addr) ([]byte, bool) {
			k, ok := keys[u]
			return k, ok
		},
		ListenerConfigs: listeners,
	})
	if err != nil {
		log.Fatal(err)
	}
	log.Printf("TURN TCP em :%d", *port)
	c := make(chan os.Signal, 1)
	signal.Notify(c, os.Interrupt)
	<-c
	s.Close()
}
